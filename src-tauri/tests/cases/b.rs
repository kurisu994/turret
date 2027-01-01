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
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use crate::support::m11_fixtures::{
    audit_gitconfig_file_readonly, BareRemoteFixture, CloneSide, DualCloneFixture,
    HostGitConfigAuditSnapshot, IsolatedGitConfigFixture, SlowTransportFixture,
};

use turret_lib::env_fix::EnvFixState;
use turret_lib::git::cli_writer::{
    active_sync_operation_count, cancel_sync, clone_repo_with_test_hooks, execute_operation_exit,
    fetch_remote_with_env, pull_remote_with_env, push_remote_with_env, stage_paths,
    wait_for_clone_cancelling, CloneTestHooks, OperationExitRequest,
};
use turret_lib::git::state::OperationExitAction;
use turret_lib::ipc::{
    is_allowed_repo_identity_git_key, parse_git_clone_progress_chunk, validate_clone_stream_frame,
    validate_repo_identity_update_request, validate_sync_stream_frame, AmendBaselineRequest,
    AppError, AppErrorCode, BookmarkMutationRequest, BranchCreateRequest, BranchDeleteRequest,
    BranchOperationResponse, BranchRenameRequest, CheckoutRefRequest, CloneCancelRequest,
    CloneCleanupStatus, ClonePhase, CloneProgressStreamAccumulator, CloneRepoRequest,
    CloneStreamFrame, CloneTerminalKind, CommitDetailRequest, CommitHistoryRequest, CommitRequest,
    DiffBasis, DiffKind, DiffRequest, FetchRequest, FileChangeStatus, GpgSignFieldPatch,
    GpgSignSetting, HeadKind, IdentityValueOrigin, InitRepoRequest, LayoutSnapshot,
    ListRefsRequest, MergeBranchRequest, PullRequest, PullStrategy, PushRequest,
    RebaseBranchRequest, RefKind, RefSelectionIntent, RepoIdentityField, RepoIdentityGitConfigKey,
    RepoIdentityPatchOp, RepoIdentityRequest, RepoIdentitySnapshot, RepoIdentityUpdateRequest,
    RepoOperationKind, RepoSnapshot, StagePathsRequest, StringFieldPatch, SyncAuthMode,
    SyncStreamFrame, WindowFocusOutcome, WindowFocusRequest, WindowKind,
};
use turret_lib::platform::{
    build_git_command_spec, build_std_command_os, create_dir_reparse_or_symlink_for_test,
    create_file_symlink_for_test, current_platform, default_git_program, is_executable_file,
    is_process_alive, is_symlink_or_reparse_point, normalize_os_path, set_executable_permissions,
    symlink_file_identity, AuthMode, ExclusiveTempDir, FileIdentity, OsCommandSpec,
    PathResolutionMode, PlatformTarget,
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

/// 全隔离应用数据夹具 + 独立诱饵 `bookmarks.json` 守卫 + 独立 `decoy-home/.gitconfig` 哈希审计（I-R2-P1-06：零访问真实宿主 `~/.gitconfig`）
struct IsolatedBAppDataFixture {
    _root_guard: ExclusiveTempDir,
    fixture_root: PathBuf,
    active_data_dir: PathBuf,
    decoy_data_dir: PathBuf,
    decoy_bookmarks_path: PathBuf,
    decoy_digest_before: DecoyBookmarksDigest,
    decoy_gitconfig_path: PathBuf,
    decoy_gitconfig_before: HostGitConfigAuditSnapshot,
    git_iso_root: PathBuf,
}

impl IsolatedBAppDataFixture {
    fn new(label: &str) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-11c-b-{label}"));
        let fixture_root =
            fs::canonicalize(root_guard.path()).unwrap_or_else(|_| root_guard.path().to_path_buf());
        let active_data_dir = fixture_root.join("active-app-data");
        let decoy_data_dir = fixture_root.join("decoy-app-data");
        let decoy_home_dir = fixture_root.join("decoy-home");
        let git_iso_root = fixture_root.join("default-git-iso");
        fs::create_dir_all(&active_data_dir).expect("create isolated active app-data dir");
        fs::create_dir_all(&decoy_data_dir).expect("create isolated decoy app-data dir");
        fs::create_dir_all(&decoy_home_dir).expect("create isolated decoy home dir");
        fs::create_dir_all(&git_iso_root).expect("create isolated default git env dir");
        let _ = build_isolated_extra_envs(&git_iso_root, None);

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

        let decoy_gitconfig_path = decoy_home_dir.join(".gitconfig");
        fs::write(
            &decoy_gitconfig_path,
            b"[user]\n\tname = Decoy B-Track Sentinel\n\temail = decoy-b@invalid.local\n",
        )
        .expect("write isolated decoy .gitconfig");
        let decoy_gitconfig_before = audit_gitconfig_file_readonly(&decoy_gitconfig_path)
            .expect("audit isolated decoy .gitconfig before test");

        Self {
            _root_guard: root_guard,
            fixture_root,
            active_data_dir,
            decoy_data_dir,
            decoy_bookmarks_path,
            decoy_digest_before,
            decoy_gitconfig_path,
            decoy_gitconfig_before,
            git_iso_root,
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
        // 统一在首次 Git 操作前为测试 AppState 注入夹具专属隔离 HOME / XDG / GIT_CONFIG_GLOBAL / NOSYSTEM 与固定提交时间（I-R1-P1-01 / RES-R1-P1-04 / RES-R1-P2-01），
        // 若用例后续显式调用 `set_git_env_overrides` 则会覆盖此默认隔离配置
        state.set_git_env_overrides(build_isolated_extra_envs(&self.git_iso_root, None));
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

        let decoy_gitconfig_after = audit_gitconfig_file_readonly(&self.decoy_gitconfig_path)
            .expect("audit isolated decoy .gitconfig after test");
        assert_eq!(
            decoy_gitconfig_after, self.decoy_gitconfig_before,
            "isolated decoy .gitconfig must remain unchanged across b-track acceptance tests"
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
        (OsString::from("GIT_ATTR_NOSYSTEM"), OsString::from("1")),
        (
            OsString::from("GIT_AUTHOR_DATE"),
            OsString::from("1720000000 +0000"),
        ),
        (
            OsString::from("GIT_COMMITTER_DATE"),
            OsString::from("1720000000 +0000"),
        ),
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
    cmd.env("PATH", env_state.merged_path_env());
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GCM_INTERACTIVE", "never");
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
            cmd.env("PATH", env_state.merged_path_env());
            for (k, v) in extra_envs {
                cmd.env(k, v);
            }
            cmd.env("GIT_TERMINAL_PROMPT", "0");
            cmd.env("GCM_INTERACTIVE", "never");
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

# I-R2-P1-15：严格校验 Git 传入的实际签名选键参数（-u / --local-user / -bsau <key>）与测试身份配置的 keyId 完全匹配
requested_key = None
j = 0
while j < len(argv):
    tok = argv[j]
    if tok in ("-u", "--local-user") and j + 1 < len(argv):
        requested_key = argv[j + 1]
        j += 2
        continue
    if tok.startswith("--local-user="):
        requested_key = tok.split("=", 1)[1]
    elif tok.startswith("-u") and len(tok) > 2:
        requested_key = tok[2:]
    elif tok.startswith("-") and not tok.startswith("--") and tok.endswith("u") and j + 1 < len(argv):
        requested_key = argv[j + 1]
        j += 2
        continue
    j += 1

if requested_key != key_id:
    write_status(f"[GNUPG:] INV_SGNR 0 {requested_key or ''}\n[GNUPG:] FAILURE sign 1\n")
    sys.stderr.write(
        f"gpg: skipped \"{requested_key}\": requested signing key does not match isolated keyId \"{key_id}\"\n"
    )
    sys.stderr.flush()
    sys.exit(2)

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
                expected_target_oid: None,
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
                expected_target_oid: None,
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

        let root_commit_raw =
            run_readonly_git_probe(&root_repo_dir, probe_iso.path(), &["cat-file", "-p", "HEAD"]);
        assert!(
            root_commit_raw.contains("1720000000 +0000"),
            "RES-R1-P2-01: real app root commit must use deterministic fixed timestamp: {root_commit_raw}"
        );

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

            // 6b-2（I-R2-P1-15）：切回 allow 但将 user.signingkey 改为不匹配测试键 -> 替身选键核对必须拒绝并保留暂存区
            gpg_double.set_mode("allow");
            assert!(build_isolated_git_cmd(
                &sign_repo_dir,
                sign_work.path(),
                &["config", "--local", "user.signingkey", "WRONG_UNMATCHED_KEY"],
                false,
            )
            .status()
            .expect("set wrong signingkey")
            .success());
            let wrong_key_err = commands::repo_commit_in_state(
                &state,
                CommitRequest {
                    repo_id: sign_repo_id.clone(),
                    subject: "feat: mismatched signing key must be rejected".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-11c-b06-sign-wrong-key".to_string(),
                    expected_state_version: after_deny.state_version,
                    expected_index_version: after_deny.index_version,
                },
            )
            .await
            .expect_err("commit with mismatched user.signingkey must fail strict key-selection check");
            assert_eq!(wrong_key_err.code, AppErrorCode::GitCliFailed);
            assert_eq!(
                run_readonly_git_probe(&sign_repo_dir, sign_work.path(), &["rev-parse", "HEAD"]),
                signed_head_oid
            );
            let _ = commands::repo_close_in_state(&state, sign_repo_id).await;
        }

        // --- 7（I-R2-P1-15）. 受控 SSH Agent（SSH_AUTH_SOCK）前后台分离、拒绝与等待期取消进程树回收 ---
        {
            let agent_work = ExclusiveTempDir::new_or_panic("turret-11c-b06-ssh-agent");
            let agent_bare = BareRemoteFixture::new("11c-b06-ssh-agent-bare");
            let agent_client = agent_work.path().join("client");
            let agent_seed = agent_work.path().join("seed");
            let agent_iso_envs = build_isolated_extra_envs(agent_work.path(), None);

            let run_agent_git = |cwd: &Path, args: &[&str]| {
                let mut cmd = build_isolated_git_cmd(cwd, agent_work.path(), args, false);
                cmd.env("GIT_AUTHOR_DATE", "1720000300 +0000")
                    .env("GIT_COMMITTER_DATE", "1720000300 +0000");
                let out = cmd.output().expect("spawn ssh-agent fixture git");
                assert!(
                    out.status.success(),
                    "ssh-agent fixture git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            };
            run_agent_git(
                agent_work.path(),
                &[
                    "clone",
                    &agent_bare.file_url(),
                    &strip_windows_verbatim_prefix(&agent_client).to_string_lossy(),
                ],
            );
            run_agent_git(
                agent_work.path(),
                &[
                    "clone",
                    &agent_bare.file_url(),
                    &strip_windows_verbatim_prefix(&agent_seed).to_string_lossy(),
                ],
            );
            fs::write(agent_seed.join("agent_sync.txt"), b"ssh-agent-v2\n")
                .expect("write agent_sync.txt");
            run_agent_git(&agent_seed, &["add", "agent_sync.txt"]);
            run_agent_git(&agent_seed, &["commit", "-m", "feat: ssh agent remote v2"]);
            run_agent_git(&agent_seed, &["push", "origin", "main"]);
            let expected_agent_oid = agent_bare
                .ref_oid("refs/heads/main")
                .expect("agent bare head oid");

            let fake_sock = strip_windows_verbatim_prefix(
                &agent_work.path().join("isolated-ssh-agent.sock"),
            )
            .to_string_lossy()
            .into_owned();
            let agent_daemon_py = agent_work.path().join("ssh_agent_daemon.py");
            let agent_proto_log = agent_work.path().join("agent_protocol_calls.jsonl");
            let agent_ready_marker = agent_work.path().join("ssh_agent_ready.json");
            let agent_py = agent_work.path().join("ssh_agent_probe.py");
            let agent_cfg = agent_work.path().join("ssh_agent_cfg.json");
            let agent_log = agent_work.path().join("ssh_agent_calls.jsonl");
            let agent_pid_marker = agent_work.path().join("ssh_agent_hang.pid");
            let py_bin = resolve_python3_for_test(&EnvFixState::new());
            let real_git_bin = strip_windows_verbatim_prefix(Path::new(
                &EnvFixState::new().resolve_git_program(None),
            ))
            .to_string_lossy()
            .into_owned();

            // RES-R1-P1-13：启动真实受控 OpenSSH Agent 二进制协议守护进程（处理 REQUEST_IDENTITIES=11 -> 12 与 SIGN_REQUEST=13 -> 14）
            let ssh_agent_daemon_src = r#"import hashlib, json, os, socket, struct, sys

sock_path = sys.argv[1]
proto_log = sys.argv[2]
ready_path = sys.argv[3]

SSH_AGENTC_REQUEST_IDENTITIES = 11
SSH_AGENT_IDENTITIES_ANSWER = 12
SSH_AGENTC_SIGN_REQUEST = 13
SSH_AGENT_SIGN_RESPONSE = 14
SSH_AGENT_FAILURE = 5

def pack_ssh_str(b: bytes) -> bytes:
    return struct.pack(">I", len(b)) + b

def unpack_ssh_str(buf: bytes, off: int):
    (n,) = struct.unpack_from(">I", buf, off)
    off += 4
    return buf[off:off+n], off + n

def recv_exact(conn, n: int) -> bytes:
    chunks = []
    rem = n
    while rem > 0:
        d = conn.recv(rem)
        if not d:
            return b""
        chunks.append(d)
        rem -= len(d)
    return b"".join(chunks)

KEY_BLOB = pack_ssh_str(b"ssh-ed25519") + pack_ssh_str(b"TURRET_ISOLATED_AGENT_PUBKEY_32B")
KEY_COMMENT = b"turret-isolated-agent-key"

use_unix = hasattr(socket, "AF_UNIX") and os.name != "nt"
if use_unix:
    sock_abs = os.path.abspath(sock_path)
    sock_dir = os.path.dirname(sock_abs)
    sock_name = os.path.basename(sock_abs)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    orig_cwd = os.getcwd()
    try:
        os.chdir(sock_dir)
        if os.path.exists(sock_name):
            os.unlink(sock_name)
        srv.bind(sock_name)
    finally:
        os.chdir(orig_cwd)
    srv.listen(8)
    endpoint = {"kind": "unix", "sockPath": sock_path}
else:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.bind(("127.0.0.1", 0))
    srv.listen(8)
    port = srv.getsockname()[1]
    with open(sock_path, "w", encoding="utf-8") as sf:
        json.dump({"host": "127.0.0.1", "port": port}, sf)
    endpoint = {"kind": "tcp", "sockPath": sock_path, "port": port}

with open(ready_path + ".tmp", "w", encoding="utf-8") as rf:
    json.dump(endpoint, rf)
os.replace(ready_path + ".tmp", ready_path)

def log_proto(entry):
    with open(proto_log, "a", encoding="utf-8") as lf:
        lf.write(json.dumps(entry) + "\n")
        lf.flush()

while True:
    try:
        conn, _ = srv.accept()
    except OSError:
        break
    with conn:
        while True:
            hdr = recv_exact(conn, 4)
            if len(hdr) < 4:
                break
            (msg_len,) = struct.unpack(">I", hdr)
            if msg_len == 0 or msg_len > 65536:
                break
            body = recv_exact(conn, msg_len)
            if len(body) < msg_len:
                break
            msg_type = body[0]
            if msg_type == SSH_AGENTC_REQUEST_IDENTITIES:
                payload = bytes([SSH_AGENT_IDENTITIES_ANSWER]) + struct.pack(">I", 1) + pack_ssh_str(KEY_BLOB) + pack_ssh_str(KEY_COMMENT)
                conn.sendall(struct.pack(">I", len(payload)) + payload)
                log_proto({"requestType": msg_type, "responseType": SSH_AGENT_IDENTITIES_ANSWER, "keyComment": KEY_COMMENT.decode("ascii")})
            elif msg_type == SSH_AGENTC_SIGN_REQUEST:
                req_blob, off = unpack_ssh_str(body, 1)
                req_data, off = unpack_ssh_str(body, off)
                if req_blob == KEY_BLOB:
                    digest = hashlib.sha256(KEY_BLOB + req_data).digest()
                    sig_blob = pack_ssh_str(b"ssh-ed25519") + pack_ssh_str(digest)
                    payload = bytes([SSH_AGENT_SIGN_RESPONSE]) + pack_ssh_str(sig_blob)
                    conn.sendall(struct.pack(">I", len(payload)) + payload)
                    log_proto({"requestType": msg_type, "responseType": SSH_AGENT_SIGN_RESPONSE, "signedBytes": len(req_data), "sigDigestHex": digest.hex()})
                else:
                    payload = bytes([SSH_AGENT_FAILURE])
                    conn.sendall(struct.pack(">I", len(payload)) + payload)
                    log_proto({"requestType": msg_type, "responseType": SSH_AGENT_FAILURE})
            else:
                payload = bytes([SSH_AGENT_FAILURE])
                conn.sendall(struct.pack(">I", len(payload)) + payload)
                log_proto({"requestType": msg_type, "responseType": SSH_AGENT_FAILURE})
"#;
            fs::write(&agent_daemon_py, ssh_agent_daemon_src.as_bytes())
                .expect("write ssh_agent_daemon.py");

            let daemon_template = build_git_command_spec(
                current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let daemon_spec = OsCommandSpec {
                program: py_bin.clone().into_os_string(),
                args: vec![
                    OsString::from("-u"),
                    strip_windows_verbatim_prefix(&agent_daemon_py).into_os_string(),
                    OsString::from(&fake_sock),
                    strip_windows_verbatim_prefix(&agent_proto_log).into_os_string(),
                    strip_windows_verbatim_prefix(&agent_ready_marker).into_os_string(),
                ],
                cwd: Some(agent_work.path().to_path_buf()),
                policy: daemon_template.policy,
            };
            let agent_daemon_stderr = agent_work.path().join("ssh_agent_daemon.stderr.log");
            let stderr_file = fs::File::create(&agent_daemon_stderr)
                .expect("create ssh_agent_daemon.stderr.log");
            let agent_daemon_child = build_std_command_os(&daemon_spec)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(stderr_file))
                .spawn()
                .expect("spawn controlled OpenSSH agent daemon");
            let ready_deadline = Instant::now() + Duration::from_secs(5);
            while !agent_ready_marker.exists() && Instant::now() < ready_deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                agent_ready_marker.exists(),
                "controlled OpenSSH agent daemon must become ready; stderr={}",
                fs::read_to_string(&agent_daemon_stderr).unwrap_or_default()
            );

            struct ChildKillGuard(std::process::Child);
            impl Drop for ChildKillGuard {
                fn drop(&mut self) {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
            let _agent_daemon_guard = ChildKillGuard(agent_daemon_child);

            let ssh_agent_py_src = r#"import json, os, signal, socket, struct, subprocess, sys, time
try:
    import msvcrt
    msvcrt.setmode(sys.stdin.fileno(), os.O_BINARY)
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
except (ImportError, AttributeError, OSError):
    pass
cfg = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "ssh_agent_cfg.json"), "r", encoding="utf-8"))
argv = sys.argv[1:]
if "-G" in argv:
    sys.exit(0)
auth_sock = os.environ.get("SSH_AUTH_SOCK", "")
has_batch = any("batchmode=yes" in a.lower() for a in argv)

def pack_ssh_str(b: bytes) -> bytes:
    return struct.pack(">I", len(b)) + b

def unpack_ssh_str(buf: bytes, off: int):
    (n,) = struct.unpack_from(">I", buf, off)
    off += 4
    return buf[off:off+n], off + n

def recv_exact(conn, n: int) -> bytes:
    chunks = []
    rem = n
    while rem > 0:
        d = conn.recv(rem)
        if not d:
            return b""
        chunks.append(d)
        rem -= len(d)
    return b"".join(chunks)

def roundtrip_agent(sock_path: str):
    if not sock_path or not os.path.exists(sock_path):
        return False, "missing_sock", ""
    use_unix = hasattr(socket, "AF_UNIX") and os.name != "nt"
    if use_unix:
        sock_abs = os.path.abspath(sock_path)
        sock_dir = os.path.dirname(sock_abs)
        sock_name = os.path.basename(sock_abs)
        c = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        c.settimeout(3.0)
        orig_cwd = os.getcwd()
        try:
            os.chdir(sock_dir)
            c.connect(sock_name)
        finally:
            os.chdir(orig_cwd)
    else:
        info = json.load(open(sock_path, "r", encoding="utf-8"))
        c = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        c.settimeout(3.0)
        c.connect((info["host"], info["port"]))
    with c:
        # 1. SSH_AGENTC_REQUEST_IDENTITIES (11)
        req1 = bytes([11])
        c.sendall(struct.pack(">I", len(req1)) + req1)
        hdr1 = recv_exact(c, 4)
        body1 = recv_exact(c, struct.unpack(">I", hdr1)[0])
        if body1[0] != 12:
            return False, "bad_identities_answer", ""
        (count,) = struct.unpack_from(">I", body1, 1)
        if count < 1:
            return False, "no_identities", ""
        key_blob, off = unpack_ssh_str(body1, 5)
        comment, _ = unpack_ssh_str(body1, off)
        # 2. SSH_AGENTC_SIGN_REQUEST (13)
        challenge = b"turret-ssh-agent-challenge-v1"
        req2 = bytes([13]) + pack_ssh_str(key_blob) + pack_ssh_str(challenge) + struct.pack(">I", 0)
        c.sendall(struct.pack(">I", len(req2)) + req2)
        hdr2 = recv_exact(c, 4)
        body2 = recv_exact(c, struct.unpack(">I", hdr2)[0])
        if body2[0] != 14:
            return False, "bad_sign_response", ""
        sig_blob, _ = unpack_ssh_str(body2, 1)
        return len(sig_blob) > 16, "ok", comment.decode("utf-8", errors="replace")

mode = cfg["mode"]
if mode == "hang_for_cancel":
    with open(cfg["callsLogPath"], "a", encoding="utf-8") as lf:
        lf.write(json.dumps({"argv": argv, "sshAuthSock": auth_sock, "hasBatchMode": has_batch, "agentVerified": False, "keyComment": "", "pid": os.getpid()}) + "\n")
        lf.flush()
    with open(cfg["pidMarkerPath"] + ".tmp", "w", encoding="utf-8") as pf:
        pf.write(str(os.getpid()))
    os.replace(cfg["pidMarkerPath"] + ".tmp", cfg["pidMarkerPath"])
    sys.stderr.write("Enter passphrase for key '/isolated/agent_key': \n")
    sys.stderr.flush()
    for s in ("SIGTERM", "SIGINT"):
        sig = getattr(signal, s, None)
        if sig is not None:
            try:
                signal.signal(sig, lambda _a, _b: os._exit(143))
            except (OSError, ValueError):
                pass
    while True:
        time.sleep(0.05)

if has_batch:
    with open(cfg["callsLogPath"], "a", encoding="utf-8") as lf:
        lf.write(json.dumps({"argv": argv, "sshAuthSock": auth_sock, "hasBatchMode": has_batch, "agentVerified": False, "keyComment": "", "pid": os.getpid()}) + "\n")
        lf.flush()
    sys.stderr.write("Permission denied (publickey,agent).\n")
    sys.stderr.flush()
    sys.exit(255)

ok_agent, agent_status, key_comment = roundtrip_agent(auth_sock)
with open(cfg["callsLogPath"], "a", encoding="utf-8") as lf:
    lf.write(json.dumps({"argv": argv, "sshAuthSock": auth_sock, "hasBatchMode": has_batch, "agentVerified": ok_agent, "agentStatus": agent_status, "keyComment": key_comment, "pid": os.getpid()}) + "\n")
    lf.flush()
if not ok_agent or key_comment != "turret-isolated-agent-key":
    sys.stderr.write(f"Permission denied (publickey,agent:{agent_status}).\n")
    sys.stderr.flush()
    sys.exit(255)
child_env = os.environ.copy()
child_env.update(cfg["env"])
kw = {"cwd": cfg["cwd"], "env": child_env}
cnw = getattr(subprocess, "CREATE_NO_WINDOW", 0)
if cnw:
    kw["creationflags"] = cnw
proc = subprocess.run([cfg["gitBin"], "upload-pack", cfg["bareRepoPath"]], **kw)
sys.exit(proc.returncode)
"#;
            fs::write(&agent_py, ssh_agent_py_src.as_bytes()).expect("write ssh_agent_probe.py");
            let agent_env_map: BTreeMap<String, String> = agent_iso_envs
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
                .collect();
            let write_agent_cfg = |mode: &str| {
                fs::write(
                    &agent_cfg,
                    serde_json::to_vec_pretty(&json!({
                        "mode": mode,
                        "expectedSock": fake_sock,
                        "callsLogPath": strip_windows_verbatim_prefix(&agent_log).to_string_lossy(),
                        "pidMarkerPath": strip_windows_verbatim_prefix(&agent_pid_marker).to_string_lossy(),
                        "gitBin": real_git_bin,
                        "bareRepoPath": strip_windows_verbatim_prefix(agent_bare.path()).to_string_lossy(),
                        "cwd": strip_windows_verbatim_prefix(agent_work.path()).to_string_lossy(),
                        "env": agent_env_map,
                    }))
                    .expect("serialize ssh_agent_cfg"),
                )
                .expect("write ssh_agent_cfg");
            };
            write_agent_cfg("allow");

            let ssh_cmd_str = format!(
                "{} -u {}",
                b08_sh_single_quote(&strip_windows_verbatim_prefix(&py_bin).to_string_lossy().replace('\\', "/")),
                b08_sh_single_quote(&strip_windows_verbatim_prefix(&agent_py).to_string_lossy().replace('\\', "/")),
            );
            run_agent_git(
                &agent_client,
                &["remote", "set-url", "origin", "ssh://turret-agent@example.invalid/repo.git"],
            );
            run_agent_git(
                &agent_client,
                &["config", "--local", "core.sshCommand", &ssh_cmd_str],
            );

            let agent_open = commands::repo_open_in_state(
                &state,
                agent_client.to_string_lossy().into_owned(),
                Some("win-11c-b06-ssh-agent"),
                None,
            )
            .await
            .expect("open ssh-agent repo");
            let agent_repo_id = agent_open.repo_id.clone();
            let mut agent_envs_with_sock = agent_iso_envs.clone();
            agent_envs_with_sock.push((OsString::from("SSH_AUTH_SOCK"), OsString::from(&fake_sock)));
            agent_envs_with_sock.push((
                OsString::from("GIT_SSH_COMMAND"),
                OsString::from(&ssh_cmd_str),
            ));
            let agent_handle = state
                .repo_manager
                .get_handle(&agent_repo_id)
                .expect("ssh-agent handle");
            agent_handle.set_git_env_overrides(agent_envs_with_sock);

            // 7a. 后台 NonInteractive 模式强制注入 BatchMode=yes，受控 SSH Agent 拒绝交互认证
            let ni_agent_err = commands::repo_fetch_with_sink_in_state(
                &state,
                FetchRequest {
                    repo_id: agent_repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-11c-b06-ssh-agent-ni".to_string(),
                    expected_state_version: agent_handle.latest_snapshot().state_version,
                },
                |_| {},
            )
            .await
            .expect_err("NonInteractive fetch must reject SSH agent auth via BatchMode=yes");
            assert_eq!(ni_agent_err.code, AppErrorCode::AuthFailed);

            // 7b. 前台 ForegroundInteractive 完整透传受控 SSH_AUTH_SOCK 并成功完成拉取
            let fg_agent_resp = commands::repo_fetch_with_sink_in_state(
                &state,
                FetchRequest {
                    repo_id: agent_repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b06-ssh-agent-fg".to_string(),
                    expected_state_version: agent_handle.latest_snapshot().state_version,
                },
                |_| {},
            )
            .await
            .expect("ForegroundInteractive fetch with isolated SSH_AUTH_SOCK must succeed");
            assert_eq!(
                fg_agent_resp
                    .refs
                    .remote_branches
                    .iter()
                    .find(|b| b.full_name == "refs/remotes/origin/main")
                    .map(|b| b.target_oid.as_str()),
                Some(expected_agent_oid.as_str())
            );
            // RES-R1-P1-13：结构化解析 SSH Agent 调用日志与二进制协议往返日志，严禁子串匹配
            #[derive(Debug, Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct SshAgentCallRecord {
                ssh_auth_sock: String,
                has_batch_mode: bool,
                agent_verified: bool,
                key_comment: String,
            }
            #[derive(Debug, Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct SshAgentProtoRecord {
                request_type: u8,
                response_type: u8,
            }
            let agent_calls_raw =
                fs::read_to_string(&agent_log).expect("read ssh_agent_calls.jsonl");
            let agent_calls: Vec<SshAgentCallRecord> = agent_calls_raw
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).expect("parse SshAgentCallRecord"))
                .collect();
            let expected_sock_norm = normalize_os_path(&fake_sock, current_platform());
            assert!(
                agent_calls.iter().any(|rec| {
                    !rec.has_batch_mode
                        && rec.agent_verified
                        && rec.key_comment == "turret-isolated-agent-key"
                        && normalize_os_path(&rec.ssh_auth_sock, current_platform())
                            == expected_sock_norm
                }),
                "RES-R1-P1-13: foreground SSH fetch must complete verified agent handshake over isolated SSH_AUTH_SOCK: {agent_calls:?}"
            );
            let proto_raw =
                fs::read_to_string(&agent_proto_log).expect("read agent_protocol_calls.jsonl");
            let proto_calls: Vec<SshAgentProtoRecord> = proto_raw
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).expect("parse SshAgentProtoRecord"))
                .collect();
            assert!(
                proto_calls
                    .iter()
                    .any(|p| p.request_type == 11 && p.response_type == 12),
                "RES-R1-P1-13: controlled SSH agent must handle REQUEST_IDENTITIES (11 -> 12): {proto_calls:?}"
            );
            assert!(
                proto_calls
                    .iter()
                    .any(|p| p.request_type == 13 && p.response_type == 14),
                "RES-R1-P1-13: controlled SSH agent must handle SIGN_REQUEST (13 -> 14): {proto_calls:?}"
            );

            // 7c. 认证等待期取消 SSH Agent 同步：必须返回 Cancelled 且受控 SSH 子进程彻底退出
            write_agent_cfg("hang_for_cancel");
            let state_cancel_agent = state.clone();
            let rid_cancel_agent = agent_repo_id.clone();
            let ver_cancel_agent = agent_handle.latest_snapshot().state_version;
            let hang_task = tokio::spawn(async move {
                commands::repo_fetch_with_sink_in_state(
                    &state_cancel_agent,
                    FetchRequest {
                        repo_id: rid_cancel_agent,
                        remote_name: Some("origin".to_string()),
                        prune: false,
                        auth_mode: SyncAuthMode::ForegroundInteractive,
                        operation_id: "op-11c-b06-ssh-agent-cancel".to_string(),
                        expected_state_version: ver_cancel_agent,
                    },
                    |_| {},
                )
                .await
            });
            let wait_pid_deadline = Instant::now() + Duration::from_secs(10);
            while !agent_pid_marker.exists() && Instant::now() < wait_pid_deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(agent_pid_marker.exists(), "hanging SSH agent probe must write PID");
            let hang_pid: u32 = fs::read_to_string(&agent_pid_marker)
                .expect("read ssh agent hang pid")
                .trim()
                .parse()
                .expect("parse ssh agent hang pid");
            let cancel_accepted = cancel_sync("op-11c-b06-ssh-agent-cancel")
                .await
                .expect("cancel hanging SSH agent fetch");
            assert!(cancel_accepted);
            let cancel_res = hang_task
                .await
                .expect("join hanging SSH agent fetch")
                .expect_err("cancelled SSH agent fetch must fail with Cancelled");
            assert_eq!(cancel_res.code, AppErrorCode::Cancelled);
            let pid_dead_deadline = Instant::now() + Duration::from_secs(5);
            while is_process_alive(hang_pid) && Instant::now() < pid_dead_deadline {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(
                !is_process_alive(hang_pid),
                "cancelled SSH agent child PID {hang_pid} must exit cleanly"
            );
            let _ = commands::repo_close_in_state(&state, agent_repo_id).await;
        }

        // --- 8（I-R2-P1-15）. 真实隔离 SSH 签名（gpg.format=ssh + ssh-keygen ed25519 + 原生 git verify-commit）---
        {
            let ssh_sign_work = ExclusiveTempDir::new_or_panic("turret-11c-b06-ssh-sign");
            let ssh_sign_repo = ssh_sign_work.path().join("repo-ssh-sign");
            fs::create_dir_all(&ssh_sign_repo).expect("create repo-ssh-sign");
            let key_path = ssh_sign_work.path().join("turret_test_ed25519");
            let pub_key_path = ssh_sign_work.path().join("turret_test_ed25519.pub");
            let allowed_signers_path = ssh_sign_work.path().join("allowed_signers");

            let ssh_keygen_bin = {
                let candidates: Vec<PathBuf> = if current_platform() == PlatformTarget::Windows {
                    vec![
                        PathBuf::from("ssh-keygen.exe"),
                        PathBuf::from(r"C:\Windows\System32\OpenSSH\ssh-keygen.exe"),
                    ]
                } else {
                    vec![
                        PathBuf::from("/usr/bin/ssh-keygen"),
                        PathBuf::from("ssh-keygen"),
                    ]
                };
                candidates
                    .into_iter()
                    .find(|p| p.is_file() || !p.is_absolute())
                    .unwrap_or_else(|| PathBuf::from("ssh-keygen"))
            };
            let keygen_out = Command::new(&ssh_keygen_bin)
                .args(["-t", "ed25519", "-N", "", "-C", "ssh-sign@turret.local", "-f"])
                .arg(&key_path)
                .output()
                .expect("invoke ssh-keygen to create isolated ed25519 keypair");
            assert!(
                keygen_out.status.success(),
                "ssh-keygen failed: {}",
                String::from_utf8_lossy(&keygen_out.stderr)
            );
            let pub_key_line = fs::read_to_string(&pub_key_path)
                .expect("read generated ed25519 public key")
                .trim()
                .to_string();
            fs::write(
                &allowed_signers_path,
                format!("ssh-sign@turret.local {pub_key_line}\n"),
            )
            .expect("write isolated allowed_signers");

            let run_ssh_sign_git = |args: &[&str]| {
                let mut cmd = build_isolated_git_cmd(&ssh_sign_repo, ssh_sign_work.path(), args, false);
                cmd.env("GIT_AUTHOR_DATE", "1720000400 +0000")
                    .env("GIT_COMMITTER_DATE", "1720000400 +0000");
                let out = cmd.output().expect("spawn ssh-sign git");
                assert!(
                    out.status.success(),
                    "ssh-sign git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            };
            run_ssh_sign_git(&["init", "--template=", "-b", "main"]);
            run_ssh_sign_git(&["config", "--local", "user.name", "Turret SSH Signer"]);
            run_ssh_sign_git(&["config", "--local", "user.email", "ssh-sign@turret.local"]);
            run_ssh_sign_git(&["config", "--local", "gpg.format", "ssh"]);
            run_ssh_sign_git(&[
                "config",
                "--local",
                "user.signingkey",
                &strip_windows_verbatim_prefix(&key_path)
                    .to_string_lossy()
                    .replace('\\', "/"),
            ]);
            run_ssh_sign_git(&[
                "config",
                "--local",
                "gpg.ssh.allowedSignersFile",
                &strip_windows_verbatim_prefix(&allowed_signers_path)
                    .to_string_lossy()
                    .replace('\\', "/"),
            ]);
            run_ssh_sign_git(&["config", "--local", "commit.gpgsign", "true"]);
            fs::write(ssh_sign_repo.join("base.txt"), b"ssh-sign-base\n").expect("write base");
            run_ssh_sign_git(&["add", "base.txt"]);
            run_ssh_sign_git(&["-c", "commit.gpgsign=false", "commit", "-m", "chore: base"]);

            let ssh_sign_open = commands::repo_open_in_state(
                &state,
                ssh_sign_repo.to_string_lossy().into_owned(),
                Some("win-11c-b06-ssh-sign"),
                None,
            )
            .await
            .expect("open ssh-sign repo");
            let ssh_sign_repo_id = ssh_sign_open.repo_id.clone();
            let ssh_sign_handle = state
                .repo_manager
                .get_handle(&ssh_sign_repo_id)
                .expect("ssh-sign handle");
            let mut ssh_sign_envs = build_isolated_extra_envs(ssh_sign_work.path(), None);
            ssh_sign_envs.push((
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1720000400 +0000"),
            ));
            ssh_sign_envs.push((
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1720000400 +0000"),
            ));
            ssh_sign_handle.set_git_env_overrides(ssh_sign_envs);

            fs::write(ssh_sign_repo.join("signed_ssh.txt"), b"verified by ed25519\n")
                .expect("write signed_ssh.txt");
            let snap_ss0 = commands::repo_get_snapshot_in_state(&state, ssh_sign_repo_id.clone())
                .await
                .expect("refresh before ssh-sign stage");
            let staged_ss = commands::repo_stage_paths_in_state(
                &state,
                StagePathsRequest {
                    repo_id: ssh_sign_repo_id.clone(),
                    paths: vec!["signed_ssh.txt".to_string()],
                    operation_id: "op-11c-b06-ssh-sign-stage".to_string(),
                    expected_state_version: snap_ss0.state_version,
                    expected_index_version: snap_ss0.index_version,
                },
            )
            .await
            .expect("stage signed_ssh.txt");
            let committed_ss = commands::repo_commit_in_state(
                &state,
                CommitRequest {
                    repo_id: ssh_sign_repo_id.clone(),
                    subject: "feat: real isolated ssh signed commit".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-11c-b06-ssh-sign-commit".to_string(),
                    expected_state_version: staged_ss.state_version,
                    expected_index_version: staged_ss.index_version,
                },
            )
            .await
            .expect("real isolated gpg.format=ssh commit must succeed");
            let ssh_signed_oid = committed_ss.head_oid.clone().expect("ssh signed head oid");
            let raw_ssh_commit =
                run_readonly_git_probe(&ssh_sign_repo, ssh_sign_work.path(), &["cat-file", "-p", "HEAD"]);
            assert!(
                raw_ssh_commit.contains("gpgsig -----BEGIN SSH SIGNATURE-----"),
                "real SSH signed commit must embed real SSH SIGNATURE block:\n{raw_ssh_commit}"
            );
            let verify_ssh_out = build_isolated_git_cmd(
                &ssh_sign_repo,
                ssh_sign_work.path(),
                &["verify-commit", "HEAD"],
                true,
            )
            .output()
            .expect("run native git verify-commit HEAD for SSH signature");
            assert!(
                verify_ssh_out.status.success(),
                "native git verify-commit HEAD must verify real ed25519 SSH signature:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&verify_ssh_out.stdout),
                String::from_utf8_lossy(&verify_ssh_out.stderr)
            );

            // 8b. 破坏 user.signingkey 指向不存在密钥 -> 提交失败且保留暂存区改动
            run_ssh_sign_git(&[
                "config",
                "--local",
                "user.signingkey",
                &strip_windows_verbatim_prefix(&ssh_sign_work.path().join("missing_key"))
                    .to_string_lossy()
                    .replace('\\', "/"),
            ]);
            fs::write(ssh_sign_repo.join("bad_ssh_key.txt"), b"must stay staged\n")
                .expect("write bad_ssh_key.txt");
            let snap_ss1 = commands::repo_get_snapshot_in_state(&state, ssh_sign_repo_id.clone())
                .await
                .expect("refresh before bad ssh key");
            let staged_ss1 = commands::repo_stage_paths_in_state(
                &state,
                StagePathsRequest {
                    repo_id: ssh_sign_repo_id.clone(),
                    paths: vec!["bad_ssh_key.txt".to_string()],
                    operation_id: "op-11c-b06-ssh-sign-stage-bad".to_string(),
                    expected_state_version: snap_ss1.state_version,
                    expected_index_version: snap_ss1.index_version,
                },
            )
            .await
            .expect("stage bad_ssh_key.txt");
            let bad_ssh_err = commands::repo_commit_in_state(
                &state,
                CommitRequest {
                    repo_id: ssh_sign_repo_id.clone(),
                    subject: "feat: bad ssh key must fail".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-11c-b06-ssh-sign-commit-bad".to_string(),
                    expected_state_version: staged_ss1.state_version,
                    expected_index_version: staged_ss1.index_version,
                },
            )
            .await
            .expect_err("commit with missing SSH signing key must fail");
            assert_eq!(bad_ssh_err.code, AppErrorCode::GitCliFailed);
            assert_eq!(
                run_readonly_git_probe(&ssh_sign_repo, ssh_sign_work.path(), &["rev-parse", "HEAD"]),
                ssh_signed_oid
            );
            let after_bad_ssh =
                commands::repo_get_snapshot_in_state(&state, ssh_sign_repo_id.clone())
                    .await
                    .expect("refresh after bad ssh key");
            assert!(after_bad_ssh.allowed_actions.has_staged_changes);
            let _ = commands::repo_close_in_state(&state, ssh_sign_repo_id).await;
        }

        // --- 9（I-R2-P1-15）. 受控 Git LFS 同步（allow 传输校验 / auth 拒绝 / 慢传取消整树退出）---
        {
            let lfs_work = ExclusiveTempDir::new_or_panic("turret-11c-b06-git-lfs");
            let lfs_bare = BareRemoteFixture::new("11c-b06-lfs-bare");
            let lfs_client = lfs_work.path().join("lfs-client");
            let lfs_bin_dir = lfs_work.path().join("bin");
            let lfs_local_store = lfs_work.path().join("lfs-local-objects");
            let lfs_remote_store = lfs_work.path().join("lfs-remote-objects");
            for d in [&lfs_bin_dir, &lfs_local_store, &lfs_remote_store] {
                fs::create_dir_all(d).expect("create lfs isolated dir");
            }
            let lfs_cfg_path = lfs_work.path().join("lfs_cfg.json");
            let lfs_log_path = lfs_work.path().join("lfs_calls.jsonl");
            let lfs_pid_path = lfs_work.path().join("lfs_hang.pid");
            let lfs_py_path = lfs_work.path().join("fake_git_lfs.py");
            let py_bin = resolve_python3_for_test(&EnvFixState::new());

            let fake_lfs_py = r#"import hashlib, json, os, shutil, signal, subprocess, sys, time
cfg = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "lfs_cfg.json"), "r", encoding="utf-8"))
argv = sys.argv[1:]
sub = argv[0] if argv else ""

def log_call(extra):
    rec = {"sub": sub, "argv": argv, "pid": os.getpid()}
    rec.update(extra)
    with open(cfg["callsLogPath"], "a", encoding="utf-8") as lf:
        lf.write(json.dumps(rec) + "\n")
        lf.flush()

if sub == "clean":
    data = sys.stdin.buffer.read()
    oid = hashlib.sha256(data).hexdigest()
    obj_path = os.path.join(cfg["localStore"], oid)
    with open(obj_path, "wb") as of:
        of.write(data)
    ptr = f"version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {len(data)}\n"
    log_call({"cleanedOid": oid, "size": len(data)})
    sys.stdout.write(ptr)
    sys.stdout.flush()
    sys.exit(0)
if sub == "smudge":
    ptr_text = sys.stdin.buffer.read().decode("utf-8", errors="replace")
    oid = None
    for line in ptr_text.splitlines():
        if line.startswith("oid sha256:"):
            oid = line.split("oid sha256:", 1)[1].strip()
    log_call({"smudgedOid": oid})
    if oid:
        p = os.path.join(cfg["localStore"], oid)
        if os.path.isfile(p):
            sys.stdout.buffer.write(open(p, "rb").read())
            sys.stdout.flush()
            sys.exit(0)
    sys.stdout.write(ptr_text)
    sys.exit(0)
if sub == "pre-push":
    stdin_text = sys.stdin.read()
    ref_lines = [ln.strip() for ln in stdin_text.splitlines() if ln.strip()]
    mode = cfg["mode"]
    # RES-R1-P1-13：严格按 stdin 推送引用范围发现被引用 LFS 指针对象集合，绝不盲目复制 localStore 全部文件
    referenced_oids = set()
    zero_oid = "0" * 40
    git_bin = cfg["gitBin"]
    kw = {"capture_output": True}
    cnw = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    if cnw:
        kw["creationflags"] = cnw
    for ln in ref_lines:
        parts = ln.split()
        if len(parts) < 4:
            continue
        _lref, loid, _rref, roid = parts[:4]
        if loid == zero_oid:
            continue
        rev_args = [git_bin, "--no-optional-locks", "rev-list", loid]
        if roid != zero_oid:
            rev_args.append("^" + roid)
        rev_out = subprocess.run(rev_args, **kw)
        if rev_out.returncode != 0:
            continue
        for commit_oid in rev_out.stdout.decode("utf-8", errors="replace").splitlines():
            commit_oid = commit_oid.strip()
            if not commit_oid:
                continue
            tree_out = subprocess.run([git_bin, "--no-optional-locks", "ls-tree", "-r", commit_oid], **kw)
            if tree_out.returncode != 0:
                continue
            for tline in tree_out.stdout.decode("utf-8", errors="replace").splitlines():
                if "\t" not in tline:
                    continue
                meta_part, _path = tline.split("\t", 1)
                mparts = meta_part.split()
                if len(mparts) >= 3 and mparts[1] == "blob":
                    blob_out = subprocess.run([git_bin, "--no-optional-locks", "cat-file", "blob", mparts[2]], **kw)
                    if blob_out.returncode == 0 and blob_out.stdout.startswith(b"version https://git-lfs.github.com/spec/v1\n"):
                        for pline in blob_out.stdout.decode("utf-8", errors="replace").splitlines():
                            if pline.startswith("oid sha256:"):
                                referenced_oids.add(pline.split("oid sha256:", 1)[1].strip())
    log_call({"mode": mode, "refLines": ref_lines, "referencedOids": sorted(referenced_oids)})
    if mode == "deny":
        sys.stderr.write("batch response: Authentication required: LFS authorization denied\n")
        sys.stderr.flush()
        sys.exit(2)
    if mode == "hang_for_cancel":
        with open(cfg["pidMarkerPath"] + ".tmp", "w", encoding="utf-8") as pf:
            pf.write(str(os.getpid()))
        os.replace(cfg["pidMarkerPath"] + ".tmp", cfg["pidMarkerPath"])
        sys.stderr.write("Uploading LFS objects:   0% (0/1), 0 B | 0 B/s\n")
        sys.stderr.flush()
        for s in ("SIGTERM", "SIGINT"):
            sig = getattr(signal, s, None)
            if sig is not None:
                try:
                    signal.signal(sig, lambda _a, _b: os._exit(143))
                except (OSError, ValueError):
                    pass
        while True:
            time.sleep(0.05)
    for oid in sorted(referenced_oids):
        src = os.path.join(cfg["localStore"], oid)
        dst = os.path.join(cfg["remoteStore"], oid)
        if os.path.isfile(src):
            shutil.copy2(src, dst)
    sys.stderr.write(f"Uploading LFS objects: 100% ({len(referenced_oids)}/{len(referenced_oids)}), done.\n")
    sys.stderr.flush()
    sys.exit(0)
log_call({})
sys.exit(0)
"#;
            fs::write(&lfs_py_path, fake_lfs_py.as_bytes()).expect("write fake_git_lfs.py");
            let real_git_for_lfs = strip_windows_verbatim_prefix(Path::new(
                &EnvFixState::new().resolve_git_program(None),
            ))
            .to_string_lossy()
            .into_owned();
            let write_lfs_cfg = |mode: &str| {
                fs::write(
                    &lfs_cfg_path,
                    serde_json::to_vec_pretty(&json!({
                        "mode": mode,
                        "gitBin": real_git_for_lfs,
                        "localStore": strip_windows_verbatim_prefix(&lfs_local_store).to_string_lossy(),
                        "remoteStore": strip_windows_verbatim_prefix(&lfs_remote_store).to_string_lossy(),
                        "callsLogPath": strip_windows_verbatim_prefix(&lfs_log_path).to_string_lossy(),
                        "pidMarkerPath": strip_windows_verbatim_prefix(&lfs_pid_path).to_string_lossy(),
                    }))
                    .expect("serialize lfs_cfg"),
                )
                .expect("write lfs_cfg");
            };
            write_lfs_cfg("allow");

            let lfs_exe_path = match current_platform() {
                PlatformTarget::Windows => {
                    let p = lfs_bin_dir.join("git-lfs.cmd");
                    fs::write(
                        &p,
                        format!(
                            "@echo off\r\n\"{}\" -u \"{}\" %*\r\n",
                            strip_windows_verbatim_prefix(&py_bin).display(),
                            strip_windows_verbatim_prefix(&lfs_py_path).display()
                        ),
                    )
                    .expect("write git-lfs.cmd");
                    p
                }
                PlatformTarget::MacOs | PlatformTarget::Linux => {
                    let p = lfs_bin_dir.join("git-lfs");
                    fs::write(
                        &p,
                        format!(
                            "#!/bin/sh\nexec {} -u {} \"$@\"\n",
                            b08_sh_single_quote(&py_bin.to_string_lossy()),
                            b08_sh_single_quote(&lfs_py_path.to_string_lossy())
                        ),
                    )
                    .expect("write git-lfs");
                    set_executable_permissions(&p).expect("chmod git-lfs");
                    p
                }
            };
            let _ = &lfs_exe_path;

            let orig_path = std::env::var_os("PATH").unwrap_or_default();
            let path_sep = if current_platform() == PlatformTarget::Windows {
                ";"
            } else {
                ":"
            };
            let lfs_path_env = format!(
                "{}{path_sep}{}",
                strip_windows_verbatim_prefix(&lfs_bin_dir).display(),
                orig_path.to_string_lossy()
            );
            let mut lfs_envs = build_isolated_extra_envs(lfs_work.path(), None);
            lfs_envs.push((OsString::from("PATH"), OsString::from(&lfs_path_env)));
            lfs_envs.push((
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1720000500 +0000"),
            ));
            lfs_envs.push((
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1720000500 +0000"),
            ));

            let run_lfs_git = |cwd: &Path, args: &[&str]| {
                let mut cmd = build_isolated_git_cmd(cwd, lfs_work.path(), args, false);
                for (k, v) in &lfs_envs {
                    cmd.env(k, v);
                }
                let out = cmd.output().expect("spawn lfs fixture git");
                assert!(
                    out.status.success(),
                    "lfs fixture git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            };
            run_lfs_git(
                lfs_work.path(),
                &[
                    "clone",
                    &lfs_bare.file_url(),
                    &strip_windows_verbatim_prefix(&lfs_client).to_string_lossy(),
                ],
            );
            run_lfs_git(&lfs_client, &["checkout", "-B", "main"]);
            run_lfs_git(&lfs_client, &["config", "--local", "user.name", "LFS Seed"]);
            run_lfs_git(
                &lfs_client,
                &["config", "--local", "user.email", "lfs-seed@turret.local"],
            );
            run_lfs_git(&lfs_client, &["config", "--local", "commit.gpgsign", "false"]);
            fs::write(lfs_client.join("README.md"), b"# LFS Seed Repo\n").expect("write lfs README");
            run_lfs_git(&lfs_client, &["add", "README.md"]);
            run_lfs_git(&lfs_client, &["commit", "-m", "chore: seed lfs base commit"]);
            run_lfs_git(&lfs_client, &["push", "-u", "origin", "main"]);

            run_lfs_git(&lfs_client, &["config", "--local", "filter.lfs.clean", "git-lfs clean -- %f"]);
            run_lfs_git(&lfs_client, &["config", "--local", "filter.lfs.smudge", "git-lfs smudge -- %f"]);
            run_lfs_git(&lfs_client, &["config", "--local", "filter.lfs.required", "true"]);
            let hooks_dir = lfs_client.join(".git").join("hooks");
            fs::create_dir_all(&hooks_dir).expect("create hooks dir for lfs");
            let pre_push_hook = hooks_dir.join("pre-push");
            fs::write(
                &pre_push_hook,
                b"#!/bin/sh\nexec git-lfs pre-push \"$@\"\n",
            )
            .expect("write lfs pre-push hook");
            set_executable_permissions(&pre_push_hook).expect("chmod lfs pre-push hook");
            fs::write(
                lfs_client.join(".gitattributes"),
                b"*.lfsbin filter=lfs diff=lfs merge=lfs -text\n",
            )
            .expect("write .gitattributes");
            let lfs_payload = b"TURRET_LFS_BINARY_PAYLOAD_0123456789\n";
            let expected_lfs_sha = compute_sha256_hex(lfs_payload);
            // RES-R1-P1-13：植入未被任何提交引用的孤儿本地 LFS 对象，验证 pre-push 仅上传被推送引用可达的对象
            let orphan_lfs_payload = b"TURRET_UNREFERENCED_ORPHAN_LFS_OBJECT\n";
            let orphan_lfs_sha = compute_sha256_hex(orphan_lfs_payload);
            fs::write(lfs_local_store.join(&orphan_lfs_sha), orphan_lfs_payload)
                .expect("plant unreferenced orphan LFS object");
            fs::write(lfs_client.join("asset.lfsbin"), lfs_payload).expect("write asset.lfsbin");
            run_lfs_git(&lfs_client, &["add", ".gitattributes", "asset.lfsbin"]);
            run_lfs_git(&lfs_client, &["commit", "-m", "feat: add lfs asset"]);
            let local_lfs_oid = run_readonly_git_probe(&lfs_client, lfs_work.path(), &["rev-parse", "HEAD"]);
            let bare_before_lfs = lfs_bare.ref_oid("refs/heads/main").expect("bare oid before lfs");

            let lfs_open = commands::repo_open_in_state(
                &state,
                lfs_client.to_string_lossy().into_owned(),
                Some("win-11c-b06-lfs"),
                None,
            )
            .await
            .expect("open lfs repo");
            let lfs_repo_id = lfs_open.repo_id.clone();
            let lfs_handle = state
                .repo_manager
                .get_handle(&lfs_repo_id)
                .expect("lfs handle");
            lfs_handle.set_git_env_overrides(lfs_envs.clone());

            let list_remote_lfs_objects = || -> Vec<String> {
                let mut names: Vec<String> = fs::read_dir(&lfs_remote_store)
                    .expect("read lfs_remote_store")
                    .map(|e| e.expect("dir entry").file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                names
            };

            // 9a（裁定四 + RES-R1-P1-13）. LFS 认证拒绝由本地 pre-push hook 触发且 trace2 证实，必须精确分类为唯一错误码 HookFailed，保留脱敏认证拒绝原因且远端 0 对象
            write_lfs_cfg("deny");
            let lfs_deny_err = commands::repo_push_with_sink_in_state(
                &state,
                PushRequest {
                    repo_id: lfs_repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    set_upstream: false,
                    publish: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b06-lfs-deny".to_string(),
                    expected_state_version: lfs_handle.latest_snapshot().state_version,
                },
                |_| {},
            )
            .await
            .expect_err("LFS auth deny must fail push");
            assert_eq!(
                lfs_deny_err.code,
                AppErrorCode::HookFailed,
                "RES-R1-P1-13 (Ruling 4): trace2-confirmed local pre-push LFS auth rejection must classify uniquely as HookFailed, got: {lfs_deny_err:?}"
            );
            assert!(
                lfs_deny_err.message.contains("Authentication required")
                    || lfs_deny_err.message.contains("LFS authorization denied"),
                "LFS auth deny message must preserve sanitized auth rejection reason: {lfs_deny_err:?}"
            );
            assert_eq!(
                lfs_bare.ref_oid("refs/heads/main").as_deref(),
                Some(bare_before_lfs.as_str()),
                "denied LFS push must not advance bare remote ref"
            );
            assert!(
                list_remote_lfs_objects().is_empty(),
                "denied LFS push must upload zero objects to remote store"
            );

            // 9b. 慢速 LFS 传输中途取消：返回 Cancelled、LFS 进程退出、远端引用未前进且远端 0 对象
            write_lfs_cfg("hang_for_cancel");
            let st_lfs_cancel = state.clone();
            let rid_lfs_cancel = lfs_repo_id.clone();
            let ver_lfs_cancel = lfs_handle.latest_snapshot().state_version;
            let lfs_hang_task = tokio::spawn(async move {
                commands::repo_push_with_sink_in_state(
                    &st_lfs_cancel,
                    PushRequest {
                        repo_id: rid_lfs_cancel,
                        remote_name: Some("origin".to_string()),
                        branch_name: Some("main".to_string()),
                        set_upstream: false,
                        publish: false,
                        auth_mode: SyncAuthMode::ForegroundInteractive,
                        operation_id: "op-11c-b06-lfs-cancel".to_string(),
                        expected_state_version: ver_lfs_cancel,
                    },
                    |_| {},
                )
                .await
            });
            let wait_lfs_deadline = Instant::now() + Duration::from_secs(10);
            while !lfs_pid_path.exists() && Instant::now() < wait_lfs_deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(lfs_pid_path.exists(), "hanging git-lfs pre-push must write PID");
            let lfs_hang_pid: u32 = fs::read_to_string(&lfs_pid_path)
                .expect("read lfs hang pid")
                .trim()
                .parse()
                .expect("parse lfs hang pid");
            let lfs_cancel_accepted = cancel_sync("op-11c-b06-lfs-cancel")
                .await
                .expect("cancel hanging LFS push");
            assert!(lfs_cancel_accepted);
            let lfs_cancel_err = lfs_hang_task
                .await
                .expect("join hanging LFS push")
                .expect_err("cancelled LFS push must return Cancelled");
            assert_eq!(lfs_cancel_err.code, AppErrorCode::Cancelled);
            let lfs_dead_deadline = Instant::now() + Duration::from_secs(5);
            while is_process_alive(lfs_hang_pid) && Instant::now() < lfs_dead_deadline {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(
                !is_process_alive(lfs_hang_pid),
                "cancelled git-lfs process PID {lfs_hang_pid} must exit cleanly"
            );
            assert_eq!(
                lfs_bare.ref_oid("refs/heads/main").as_deref(),
                Some(bare_before_lfs.as_str())
            );
            assert!(
                list_remote_lfs_objects().is_empty(),
                "cancelled LFS push must upload zero objects to remote store"
            );

            // 9c. LFS allow 正常传输：Push 成功、远端引用前进、受控远端仅收到被引用对象且绝不上传孤儿对象
            write_lfs_cfg("allow");
            let lfs_ok = commands::repo_push_with_sink_in_state(
                &state,
                PushRequest {
                    repo_id: lfs_repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    set_upstream: false,
                    publish: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b06-lfs-allow".to_string(),
                    expected_state_version: lfs_handle.latest_snapshot().state_version,
                },
                |_| {},
            )
            .await
            .expect("LFS allow push must succeed");
            assert!(!lfs_ok.rejected_non_fast_forward);
            assert_eq!(
                lfs_bare.ref_oid("refs/heads/main").as_deref(),
                Some(local_lfs_oid.as_str())
            );
            assert_eq!(
                list_remote_lfs_objects(),
                vec![expected_lfs_sha.clone()],
                "RES-R1-P1-13: remote LFS store must contain ONLY the pushed referenced object and NEVER the unreferenced orphan"
            );
            assert_eq!(
                fs::read(lfs_remote_store.join(&expected_lfs_sha))
                    .expect("remote LFS store must contain uploaded payload"),
                lfs_payload
            );
            assert!(
                !lfs_remote_store.join(&orphan_lfs_sha).exists(),
                "unreferenced orphan LFS object must never be uploaded"
            );
            #[derive(Debug, Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct LfsCallRecord {
                sub: String,
                #[serde(default)]
                mode: Option<String>,
                #[serde(default)]
                ref_lines: Vec<String>,
                #[serde(default)]
                referenced_oids: Vec<String>,
            }
            let lfs_calls_raw = fs::read_to_string(&lfs_log_path).expect("read lfs_calls.jsonl");
            let lfs_calls: Vec<LfsCallRecord> = lfs_calls_raw
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).expect("parse LfsCallRecord"))
                .collect();
            assert!(
                lfs_calls.iter().any(|c| {
                    c.sub == "pre-push"
                        && c.mode.as_deref() == Some("allow")
                        && c.ref_lines
                            .iter()
                            .any(|rl| rl.contains("refs/heads/main") && rl.contains(&local_lfs_oid))
                        && c.referenced_oids == vec![expected_lfs_sha.clone()]
                }),
                "RES-R1-P1-13: LFS pre-push must parse stdin ref line and resolve exact referenced OID set: {lfs_calls:?}"
            );
            let _ = commands::repo_close_in_state(&state, lfs_repo_id).await;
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
    std::thread::Builder::new()
        .name("b07-main".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let app_data_fixture = IsolatedBAppDataFixture::new("b07");
            let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
            let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-b07-probe");
            let rt = build_multi_thread_rt();

            rt.block_on(Box::pin(async {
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
                            track_upstream: false,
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
                            track_upstream: false,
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
                    let snap_after_commit =
                        commands::repo_get_snapshot_in_state(&state, repo_id.clone())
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
                    let latest_before_main =
                        commands::repo_get_snapshot_in_state(&state, repo_id.clone())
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
                            expected_target_oid: None,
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
                            expected_target_oid: Some(base_oid.clone()),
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
                            track_upstream: false,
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
                            expected_target_oid: None,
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
                            expected_target_oid: None,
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
                    let snap_dirty_2 =
                        commands::repo_get_snapshot_in_state(&state, repo_id.clone())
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
                            track_upstream: false,
                            operation_id: "op-11c-b07-ff-br".to_string(),
                            expected_state_version: snap_0.state_version,
                        },
                    )
                    .await
                    .expect("create feat/b07-ff");
                    assert_eq!(ff_br.snapshot.head_branch.as_deref(), Some("feat/b07-ff"));
                    let ff_tip =
                        dual.commit_in_a("ff_file.txt", b"fast-forward\n", "feat: ff commit");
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
                            expected_target_oid: None,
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
                            track_upstream: false,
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
                    let noff_tip =
                        dual.commit_in_a("noff_file.txt", b"no-ff\n", "feat: no-ff commit");
                    let snap_noff_co =
                        commands::repo_get_snapshot_in_state(&state, repo_id.clone())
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
                            expected_target_oid: None,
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
                            track_upstream: false,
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
                            expected_target_oid: None,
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
                    let snap_before_mc =
                        commands::repo_get_snapshot_in_state(&state, repo_id.clone())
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
                        OperationExitRequest::new(
                            OperationExitAction::Abort,
                            "op-11c-b07-mc-abort",
                        )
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
                        fs::read(dual.clone_a_path().join("shared.txt"))
                            .expect("read restored shared.txt"),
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
                        OperationExitRequest::new(
                            OperationExitAction::Continue,
                            "op-11c-b07-mc-cont",
                        )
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
                            track_upstream: false,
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
                    let _ = dual.commit_in_a(
                        "rb_feat.txt",
                        b"rb feat\n",
                        "feat: rebase feature commit",
                    );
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
                            expected_target_oid: None,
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
                            expected_target_oid: None,
                        },
                    )
                    .await
                    .expect("checkout feat/b07-rb-clean");

                    // 先验证脏工作区阻止 Rebase 且保留原修改
                    let dirty_rb_path = dual.clone_a_path().join("rb_feat.txt");
                    let dirty_rb_bytes = b"rb feat\nUNCOMMITTED DIRTY LINE\n";
                    fs::write(&dirty_rb_path, dirty_rb_bytes).expect("write dirty rb_feat.txt");
                    let snap_dirty_rb =
                        commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                            .await
                            .expect("refresh dirty rb snapshot");
                    let head_before_dirty_rb =
                        on_rb_feat.snapshot.head_oid.clone().expect("head oid");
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
                    let snap_clean_rb =
                        commands::repo_get_snapshot_in_state(&state, repo_id.clone())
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
                            track_upstream: false,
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
                            expected_target_oid: None,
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
                            expected_target_oid: None,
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
                    let rb_conflict_disk =
                        fs::read_to_string(dual.clone_a_path().join("shared.txt"))
                            .expect("read rebase conflict markers");
                    assert!(
                        rb_conflict_disk.contains("<<<<<<<")
                            && rb_conflict_disk.contains(">>>>>>>")
                    );

                    let aborted_rb = execute_operation_exit(
                        &handle,
                        OperationExitRequest::new(
                            OperationExitAction::Abort,
                            "op-11c-b07-rb-abort",
                        )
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
                        OperationExitRequest::new(
                            OperationExitAction::Continue,
                            "op-11c-b07-rb-cont",
                        )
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
            }));

            app_data_fixture.assert_isolated_unchanged();
        })
        .expect("spawn b07 test thread with 8 MiB stack")
        .join()
        .expect("b07 test thread must succeed without panic");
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
                track_upstream: false,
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
                    track_upstream: false,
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
                expected_target_oid: None,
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
                track_upstream: false,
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
                track_upstream: false,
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
                expected_target_oid: None,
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
                expected_target_oid: None,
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
                track_upstream: false,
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
                expected_target_oid: None,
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
                track_upstream: false,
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
                track_upstream: false,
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
                track_upstream: false,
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
                track_upstream: false,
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

// ============================================================================
// 波次 11D.4 · b08（Clone 慢传输进度/取消/清理竞态/交付登记）与 b09（单仓身份与 Q11 差集）
// ============================================================================

/// 跨平台限速 `git upload-pack` 包装脚本（按块延迟转发对象流、可选原子落盘 PID 标记并在终止时回收子进程）
const B08_SLOW_UPLOAD_PACK_PY: &str = r#"import json
import os
import signal
import subprocess
import sys
import threading

try:
    import msvcrt
    msvcrt.setmode(sys.stdin.fileno(), os.O_BINARY)
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
except (ImportError, AttributeError, OSError):
    pass

cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "slow_pack_cfg.json")
with open(cfg_path, "r", encoding="utf-8") as cfg_file:
    cfg = json.load(cfg_file)

proc = subprocess.Popen(
    [cfg["gitBin"], "upload-pack", *sys.argv[1:]],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
)

pid_marker = cfg.get("pidMarkerPath")
if pid_marker:
    tmp_marker = pid_marker + ".tmp"
    with open(tmp_marker, "w", encoding="utf-8") as mf:
        json.dump({"wrapperPid": os.getpid(), "uploadPackPid": proc.pid}, mf)
        mf.flush()
        os.fsync(mf.fileno())
    os.replace(tmp_marker, pid_marker)

stop_event = threading.Event()
chunk_size = max(256, int(cfg["chunkSize"]))
delay_sec = max(0.0, float(cfg["delayMs"]) / 1000.0)

def cleanup_child():
    if proc.poll() is None:
        try:
            proc.terminate()
        except OSError:
            pass
        try:
            proc.wait(timeout=0.5)
        except subprocess.TimeoutExpired:
            try:
                proc.kill()
            except OSError:
                pass
            try:
                proc.wait(timeout=0.5)
            except subprocess.TimeoutExpired:
                pass

def handle_signal(_signum, _frame):
    stop_event.set()
    cleanup_child()
    os._exit(143)

for sig_name in ("SIGTERM", "SIGINT"):
    sig = getattr(signal, sig_name, None)
    if sig is not None:
        try:
            signal.signal(sig, handle_signal)
        except (OSError, ValueError):
            pass

def forward_stdin():
    try:
        in_fd = sys.stdin.fileno()
        child_in_fd = proc.stdin.fileno()
        while not stop_event.is_set():
            data = os.read(in_fd, 4096)
            if not data:
                break
            view = memoryview(data)
            written = 0
            while written < len(view):
                n = os.write(child_in_fd, view[written:])
                if n <= 0:
                    return
                written += n
    except OSError:
        pass
    finally:
        try:
            proc.stdin.close()
        except OSError:
            pass

threading.Thread(target=forward_stdin, daemon=True).start()

exit_code = 0
try:
    child_out_fd = proc.stdout.fileno()
    out_fd = sys.stdout.fileno()
    while not stop_event.is_set():
        data = os.read(child_out_fd, chunk_size)
        if not data:
            break
        view = memoryview(data)
        written = 0
        while written < len(view):
            n = os.write(out_fd, view[written:])
            if n <= 0:
                raise BrokenPipeError("stdout closed")
            written += n
        if delay_sec > 0.0 and stop_event.wait(delay_sec):
            break
except (BrokenPipeError, OSError):
    stop_event.set()
    cleanup_child()
    exit_code = 1
finally:
    stop_event.set()
    try:
        proc.stdout.close()
    except OSError:
        pass
    try:
        proc.stdin.close()
    except OSError:
        pass
    if proc.poll() is None:
        cleanup_child()
    if exit_code == 0:
        rc = proc.poll()
        exit_code = rc if rc is not None else 1

sys.exit(exit_code)
"#;

/// 限速 `upload-pack` 包装器落盘的进程 PID 标记，用于验证取消后整棵进程树零残留
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct B08UploadPackPidMarker {
    wrapper_pid: u32,
    upload_pack_pid: u32,
}

/// 构造用于 b08 多阶段取消与屏障交互的多线程 Tokio 运行时（4 工作线程，零 Tokio 宏）
fn build_b08_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build b08 multi-thread tokio runtime")
}

/// POSIX 单引号安全转义（供 `--upload-pack=...` 组合跨平台路径）
fn b08_sh_single_quote(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

/// 在独立控制目录中写入跨平台限速 `slow_upload_pack.py` 与配置并返回 `--upload-pack` 命令字符串
fn write_b08_slow_upload_pack_fixture(
    ctrl_dir: &Path,
    env_state: &EnvFixState,
    chunk_size: usize,
    delay_ms: u64,
    pid_marker_path: Option<&Path>,
) -> String {
    fs::create_dir_all(ctrl_dir).expect("create b08 slow upload-pack ctrl dir");
    let python_bin = resolve_python3_for_test(env_state);
    let git_bin_raw = env_state.resolve_git_program(None);
    let git_bin = strip_windows_verbatim_prefix(Path::new(&git_bin_raw))
        .to_string_lossy()
        .into_owned();

    let slow_script = ctrl_dir.join("slow_upload_pack.py");
    fs::write(&slow_script, B08_SLOW_UPLOAD_PACK_PY.as_bytes())
        .expect("write b08 slow_upload_pack.py");

    let pid_marker_str = pid_marker_path.map(|p| {
        strip_windows_verbatim_prefix(p)
            .to_string_lossy()
            .into_owned()
    });
    fs::write(
        ctrl_dir.join("slow_pack_cfg.json"),
        serde_json::to_vec_pretty(&json!({
            "gitBin": git_bin,
            "chunkSize": chunk_size,
            "delayMs": delay_ms,
            "pidMarkerPath": pid_marker_str,
        }))
        .expect("serialize b08 slow_pack_cfg.json"),
    )
    .expect("write b08 slow_pack_cfg.json");

    let canonical_script = fs::canonicalize(&slow_script).unwrap_or(slow_script);
    let script_git_path = normalize_os_path(
        &strip_windows_verbatim_prefix(&canonical_script).to_string_lossy(),
        current_platform(),
    )
    .git_path;
    let python_git_path = normalize_os_path(
        &strip_windows_verbatim_prefix(&python_bin).to_string_lossy(),
        current_platform(),
    )
    .git_path;

    format!(
        "{} {}",
        b08_sh_single_quote(&python_git_path),
        b08_sh_single_quote(&script_git_path)
    )
}

/// RES-R1-P1-05（裁定二）：严格创建真实文件符号链接（绝不返回 `None` 静默跳过，绝不用目录联接替代文件链接；失败即测试失败）
fn create_file_symlink_strict_for_test(target: &Path, link: &Path) {
    create_file_symlink_for_test(target, link).unwrap_or_else(|err| {
        panic!(
            "RES-R1-P1-05 (Ruling 2): creating file symlink '{}' -> '{}' must succeed without fallback or skip: {err}",
            link.display(),
            target.display()
        )
    });
    assert!(
        is_symlink_or_reparse_point(link).unwrap_or_else(|err| {
            panic!(
                "is_symlink_or_reparse_point failed on file symlink '{}': {err}",
                link.display()
            )
        }),
        "created file symlink '{}' must be detected by is_symlink_or_reparse_point",
        link.display()
    );
    let actual_target = fs::read_link(link).unwrap_or_else(|err| {
        panic!(
            "read_link failed on created file symlink '{}': {err}",
            link.display()
        )
    });
    assert_eq!(
        fs::canonicalize(&actual_target).expect("canonicalize actual file symlink target"),
        fs::canonicalize(target).expect("canonicalize expected file symlink target"),
        "created file symlink '{}' must resolve to exact target '{}'",
        link.display(),
        target.display()
    );
}

/// RES-R1-P1-05（裁定二）：严格创建独立目录符号链接 / Windows 目录重解析点（`mklink /J`，失败即测试失败）
fn create_dir_reparse_strict_for_test(target_dir: &Path, link: &Path) {
    create_dir_reparse_or_symlink_for_test(target_dir, link).unwrap_or_else(|err| {
        panic!(
            "RES-R1-P1-05 (Ruling 2): creating directory reparse/symlink '{}' -> '{}' must succeed: {err}",
            link.display(),
            target_dir.display()
        )
    });
    assert!(
        is_symlink_or_reparse_point(link).unwrap_or_else(|err| {
            panic!(
                "is_symlink_or_reparse_point failed on directory reparse/symlink '{}': {err}",
                link.display()
            )
        }),
        "created directory reparse/symlink '{}' must be detected by is_symlink_or_reparse_point",
        link.display()
    );
    let actual_target = fs::read_link(link).unwrap_or_else(|err| {
        panic!(
            "read_link failed on created directory reparse/symlink '{}': {err}",
            link.display()
        )
    });
    assert_eq!(
        fs::canonicalize(&actual_target).expect("canonicalize actual dir reparse target"),
        fs::canonicalize(target_dir).expect("canonicalize expected dir reparse target"),
        "created directory reparse/symlink '{}' must resolve to exact target dir '{}'",
        link.display(),
        target_dir.display()
    );
}

/// 11D（b08 / b09）专用隔离应用数据与配置夹具：
/// 绝不读取真实宿主 `~/.gitconfig`，而是建立独立隔离的 `active-app-data`、`decoy-app-data/bookmarks.json`
/// 与 `decoy-home/.gitconfig` 诱饵，并验证测试全程零触碰诱饵文件。
struct IsolatedDTrackFixture {
    _root_guard: ExclusiveTempDir,
    fixture_root: PathBuf,
    active_data_dir: PathBuf,
    decoy_data_dir: PathBuf,
    decoy_bookmarks_path: PathBuf,
    decoy_digest_before: DecoyBookmarksDigest,
    decoy_gitconfig_path: PathBuf,
    decoy_gitconfig_before: HostGitConfigAuditSnapshot,
}

impl IsolatedDTrackFixture {
    fn new(label: &str) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-11d-{label}-appdata"));
        let fixture_root =
            fs::canonicalize(root_guard.path()).unwrap_or_else(|_| root_guard.path().to_path_buf());
        let active_data_dir = fixture_root.join("active-app-data");
        let decoy_data_dir = fixture_root.join("decoy-app-data");
        let decoy_home_dir = fixture_root.join("decoy-home");
        fs::create_dir_all(&active_data_dir).expect("create isolated 11d active app-data dir");
        fs::create_dir_all(&decoy_data_dir).expect("create isolated 11d decoy app-data dir");
        fs::create_dir_all(&decoy_home_dir).expect("create isolated 11d decoy home dir");

        let decoy_bookmarks_path = decoy_data_dir.join("bookmarks.json");
        let decoy_payload = json!({
            "schemaVersion": 1,
            "folders": [{
                "id": "decoy-11d-folder",
                "name": format!("Decoy 11D Folder ({label})"),
                "parentId": null,
                "sortOrder": 0
            }],
            "bookmarks": [{
                "id": "decoy-11d-bm",
                "name": "Decoy 11D Protected Repo",
                "worktreePath": "/decoy/nonexistent/turret-11d",
                "canonicalGitDirPath": "/decoy/nonexistent/turret-11d/.git",
                "folderId": "decoy-11d-folder",
                "sortOrder": 0,
                "addedAtMs": 1_720_000_000_000_u64,
                "summary": null
            }],
            "recents": []
        });
        let decoy_bytes =
            serde_json::to_vec_pretty(&decoy_payload).expect("serialize 11d decoy bookmarks.json");
        fs::write(&decoy_bookmarks_path, &decoy_bytes)
            .expect("write isolated 11d decoy bookmarks.json");
        let decoy_digest_before = digest_bookmarks_file(&decoy_bookmarks_path);
        assert!(decoy_digest_before.exists && decoy_digest_before.byte_len > 0);
        assert_ne!(
            canonicalize_path_within_fixture(&active_data_dir),
            canonicalize_path_within_fixture(&decoy_data_dir),
            "active and decoy app-data directories must remain disjoint"
        );

        let decoy_gitconfig_path = decoy_home_dir.join(".gitconfig");
        fs::write(
            &decoy_gitconfig_path,
            b"[user]\n\tname = Decoy Isolated Host User\n\temail = decoy-host@invalid.local\n",
        )
        .expect("write isolated 11d decoy .gitconfig");
        let decoy_gitconfig_before = audit_gitconfig_file_readonly(&decoy_gitconfig_path)
            .expect("audit isolated decoy .gitconfig before test");
        assert!(decoy_gitconfig_before.exists);

        Self {
            _root_guard: root_guard,
            fixture_root,
            active_data_dir,
            decoy_data_dir,
            decoy_bookmarks_path,
            decoy_digest_before,
            decoy_gitconfig_path,
            decoy_gitconfig_before,
        }
    }

    fn active_data_dir(&self) -> &Path {
        &self.active_data_dir
    }

    fn assert_state_confined(&self, state: &AppState) {
        let configured = state
            .repo_manager
            .configured_data_dir()
            .expect("11d test AppState must explicitly configure an isolated data_dir");
        let effective = state.repo_manager.data_dir();
        let configured_canon = canonicalize_path_within_fixture(&configured);
        let effective_canon = canonicalize_path_within_fixture(&effective);
        assert!(
            configured_canon.starts_with(&self.fixture_root)
                && effective_canon.starts_with(&self.fixture_root),
            "AppState data_dir escaped isolated 11d fixture root '{}'",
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
            "isolated 11d decoy bookmarks.json must remain byte-for-byte unchanged"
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
                "active bookmarks.json '{}' escaped 11d fixture root '{}'",
                canon.display(),
                self.fixture_root.display()
            );
        }

        let decoy_gitconfig_after = audit_gitconfig_file_readonly(&self.decoy_gitconfig_path)
            .expect("audit isolated decoy .gitconfig after test");
        assert_eq!(
            decoy_gitconfig_after, self.decoy_gitconfig_before,
            "isolated 11d decoy .gitconfig must remain byte-for-byte unchanged"
        );
    }
}

/// 统计指定父目录下 `.turret-clone-tmp-*` 半成品暂存目录数量（读取目录失败显式 panic，绝不静默返回 0）
fn count_clone_tmp_dirs(parent: &Path) -> usize {
    let entries = fs::read_dir(parent).unwrap_or_else(|err| {
        panic!(
            "read_dir failed while auditing clone tmp dirs in '{}': {err}",
            parent.display()
        )
    });
    let mut count = 0usize;
    for entry_res in entries {
        let entry = entry_res.unwrap_or_else(|err| {
            panic!(
                "dir entry error while auditing clone tmp dirs in '{}': {err}",
                parent.display()
            )
        });
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".turret-clone-tmp-"))
        {
            count += 1;
        }
    }
    count
}

/// 构造包含大量真实深层 Delta 对象的本地裸远端（通过 `git fast-import` + `git repack --depth=400`），
/// 使 `git clone --progress --no-local` 在 `index-pack` 阶段稳定产出真实 `Resolving deltas` 进度流并支持中途取消。
fn create_b08_heavy_delta_bare_repo(parent: &Path, isolation_root: &Path) -> (PathBuf, String) {
    let bare_dir = parent.join("heavy-delta-remote.git");
    fs::create_dir_all(&bare_dir).expect("create heavy delta bare dir");

    let init_out = build_isolated_git_cmd(
        &bare_dir,
        isolation_root,
        &["init", "--bare", "--template="],
        false,
    )
    .output()
    .expect("spawn git init --bare for heavy delta repo");
    assert!(
        init_out.status.success(),
        "git init --bare failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let mut base_lines: Vec<String> = (0..1800)
        .map(|i| format!("line-{i:04}-abcdefgh0123456789abcdefgh0123456789abcdefgh0123456789abcdefgh0123456789"))
        .collect();
    let total_commits = 1500usize;

    let mut fi_cmd = build_isolated_git_cmd(
        &bare_dir,
        isolation_root,
        &["fast-import", "--quiet"],
        false,
    );
    fi_cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut fi_child = fi_cmd.spawn().expect("spawn git fast-import");
    {
        let stdin = fi_child.stdin.as_mut().expect("fast-import stdin");
        for commit_idx in 1..=total_commits {
            let line_slot = commit_idx % base_lines.len();
            base_lines[line_slot] = format!(
                "mut-{commit_idx:04}-ZYXWVUTSRQPONMLKZYXWVUTSRQPONMLKZYXWVUTSRQPONMLKZYXWVUTSRQPONMLK"
            );
            let mut body = String::with_capacity(base_lines.len() * 82);
            for line in &base_lines {
                body.push_str(line);
                body.push('\n');
            }
            let body_bytes = body.as_bytes();
            let msg = format!("chore(delta): commit #{commit_idx}\n");
            let mut header = format!(
                "commit refs/heads/main\nmark :{commit_idx}\ncommitter Turret Delta <delta@turret.local> {} +0000\ndata {}\n{msg}",
                1_720_000_000 + commit_idx as i64,
                msg.len()
            );
            if commit_idx > 1 {
                header.push_str(&format!("from :{}\n", commit_idx - 1));
            }
            header.push_str(&format!(
                "M 100644 inline delta_payload.txt\ndata {}\n",
                body_bytes.len()
            ));
            stdin
                .write_all(header.as_bytes())
                .expect("write fast-import commit header");
            stdin
                .write_all(body_bytes)
                .expect("write fast-import blob bytes");
            stdin
                .write_all(b"\n")
                .expect("write fast-import trailing newline");
        }
    }
    let fi_out = fi_child
        .wait_with_output()
        .expect("wait for git fast-import");
    assert!(
        fi_out.status.success(),
        "git fast-import failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&fi_out.stdout),
        String::from_utf8_lossy(&fi_out.stderr)
    );

    let sym_out = build_isolated_git_cmd(
        &bare_dir,
        isolation_root,
        &["symbolic-ref", "HEAD", "refs/heads/main"],
        false,
    )
    .output()
    .expect("set HEAD on heavy delta bare repo");
    assert!(
        sym_out.status.success(),
        "symbolic-ref HEAD failed: {}",
        String::from_utf8_lossy(&sym_out.stderr)
    );

    let repack_out = build_isolated_git_cmd(
        &bare_dir,
        isolation_root,
        &["repack", "-a", "-d", "--depth=400", "--window=50", "-q"],
        false,
    )
    .output()
    .expect("repack heavy delta bare repo");
    assert!(
        repack_out.status.success(),
        "git repack heavy delta repo failed: {}",
        String::from_utf8_lossy(&repack_out.stderr)
    );

    let normalized = strip_windows_verbatim_prefix(&bare_dir)
        .to_string_lossy()
        .replace('\\', "/");
    let url = format!("file:///{}", normalized.trim_start_matches('/'));
    (bare_dir, url)
}

/// Clone 流式帧消费端严格序列校验状态机：校验单帧契约、`operation_id` 归属、`seq` 严格递增、终态互斥与终态后拒收追帧
struct CloneStreamFrameValidator {
    expected_operation_id: String,
    last_seq: u64,
    terminal_seen: Option<CloneTerminalKind>,
}

impl CloneStreamFrameValidator {
    fn new(expected_operation_id: impl Into<String>) -> Self {
        Self {
            expected_operation_id: expected_operation_id.into(),
            last_seq: 0,
            terminal_seen: None,
        }
    }

    fn accept(&mut self, frame: &CloneStreamFrame) -> Result<(), &'static str> {
        if validate_clone_stream_frame(frame).is_err() {
            return Err("invalid_frame");
        }
        if self.terminal_seen.is_some() {
            return Err("after_terminal");
        }
        let (op_id, seq, term_kind) = match frame {
            CloneStreamFrame::Progress {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, None),
            CloneStreamFrame::Completed {
                operation_id, seq, ..
            } => (
                operation_id.as_str(),
                *seq,
                Some(CloneTerminalKind::Completed),
            ),
            CloneStreamFrame::Failed {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, Some(CloneTerminalKind::Failed)),
            CloneStreamFrame::Cancelled {
                operation_id, seq, ..
            } => (
                operation_id.as_str(),
                *seq,
                Some(CloneTerminalKind::Cancelled),
            ),
        };
        if op_id != self.expected_operation_id {
            return Err("wrong_operation_id");
        }
        if seq <= self.last_seq {
            return Err("stale_or_duplicate_seq");
        }
        self.last_seq = seq;
        if let Some(kind) = term_kind {
            self.terminal_seen = Some(kind);
        }
        Ok(())
    }

    fn terminal_kind(&self) -> Option<CloneTerminalKind> {
        self.terminal_seen
    }

    fn last_seq(&self) -> u64 {
        self.last_seq
    }
}

/// 统一校验一组真实 Clone 流式帧的合法性、严格递增 `seq` 与末尾唯一终态，并返回校验器供追帧负例测试
fn assert_clone_stream_invariants(
    frames: &[CloneStreamFrame],
    expected_op_id: &str,
    expected_terminal: CloneTerminalKind,
) -> CloneStreamFrameValidator {
    assert!(
        !frames.is_empty(),
        "clone stream '{expected_op_id}' must emit at least one frame"
    );
    let mut validator = CloneStreamFrameValidator::new(expected_op_id);
    for (idx, frame) in frames.iter().enumerate() {
        validator.accept(frame).unwrap_or_else(|reason| {
            panic!("clone stream '{expected_op_id}' frame[{idx}] rejected ({reason}): {frame:?}")
        });
        if idx + 1 < frames.len() {
            assert!(
                validator.terminal_kind().is_none(),
                "terminal frame appeared before end of stream at index {idx}: {frames:?}"
            );
        }
    }
    assert_eq!(
        validator.terminal_kind(),
        Some(expected_terminal),
        "clone stream '{expected_op_id}' expected terminal {expected_terminal:?}, frames={frames:?}"
    );
    validator
}

/// 辅助验证 b08 场景 2：跨块进度解析、分片、`\r` 覆盖、阶段切换、未知总量不伪造百分比与序列守卫
fn verify_b08_progress_parser_and_sequence_guard() {
    // 1. 生产 CloneProgressStreamAccumulator 跨块分片、\r 覆盖与 6 阶段切换
    let mut chunk_acc = CloneProgressStreamAccumulator::new();
    let mut replayed = Vec::new();
    for chunk in SlowTransportFixture::progress_replay_chunks_with_cr_and_splits() {
        replayed.extend(chunk_acc.push_chunk(chunk));
    }
    replayed.extend(chunk_acc.finish());
    assert!(chunk_acc.finish().is_empty());

    for expected_phase in [
        ClonePhase::Enumerating,
        ClonePhase::Counting,
        ClonePhase::Compressing,
        ClonePhase::Receiving,
        ClonePhase::Resolving,
        ClonePhase::CheckingOut,
    ] {
        assert!(
            replayed.iter().any(|item| item.phase == expected_phase),
            "replayed clone progress missing phase {expected_phase:?}: {replayed:?}"
        );
    }
    assert!(
        replayed
            .iter()
            .any(|item| item.phase == ClonePhase::Receiving && item.percent == Some(42)),
        "split chunk 'Receiving objects:  4' + '2%' must reassemble cleanly"
    );

    // 2. 任意 UTF-8 多字节切片（2 字节步长）重组与中文路径保留
    let utf8_stream = concat!(
        "Cloning into '/tmp/克隆验收-分片'...\n",
        "remote: Counting objects:  50% (10/20)\r",
        "Receiving objects:  75% (75/100)\r",
        "Updating files: 100% (10/10), done."
    );
    let mut byte_acc = CloneProgressStreamAccumulator::new();
    let mut byte_frames = Vec::new();
    for slice in utf8_stream.as_bytes().chunks(2) {
        byte_frames.extend(byte_acc.push_bytes(slice));
    }
    byte_frames.extend(byte_acc.finish());
    assert_eq!(byte_frames.len(), 4);
    assert_eq!(byte_frames[0].phase, ClonePhase::Preparing);
    assert!(byte_frames[0]
        .message
        .as_deref()
        .is_some_and(|m| m.contains("克隆验收-分片")));
    assert_eq!(byte_frames[2].phase, ClonePhase::Receiving);
    assert_eq!(byte_frames[2].percent, Some(75));
    assert_eq!(byte_frames[3].phase, ClonePhase::CheckingOut);
    assert_eq!(byte_frames[3].percent, Some(100));

    // 3. 未知总量样本绝不伪造百分比；畸形百分比行与带伪造百分比的未知总量帧均被严格拒收
    for sample in SlowTransportFixture::unknown_total_progress_samples() {
        let parsed = parse_git_clone_progress_chunk(sample);
        assert!(
            !parsed.is_empty(),
            "unknown-total sample '{sample}' must parse phase"
        );
        for item in &parsed {
            assert_eq!(
                item.percent, None,
                "unknown-total sample '{sample}' must keep percent=None: {item:?}"
            );
            assert!(item.total.is_none());
        }
    }
    for malformed in [
        "Receiving objects: -1% (1/100)",
        "Receiving objects: 100% (0/0)",
        "Receiving objects: 50% (101/100)",
        "Receiving objects: 50%",
    ] {
        assert!(
            parse_git_clone_progress_chunk(malformed).is_empty(),
            "malformed progress chunk must be rejected: {malformed:?}"
        );
    }

    let forged_unknown_total_frame = CloneStreamFrame::Progress {
        operation_id: "op-b08-forged".to_string(),
        seq: 1,
        phase: ClonePhase::Receiving,
        percent: Some(50),
        received: Some(12),
        total: None,
        message: Some("forged percent without total".to_string()),
    };
    assert_eq!(
        validate_clone_stream_frame(&forged_unknown_total_frame)
            .expect_err("forged percent with total=None must fail validation")
            .code,
        AppErrorCode::InvalidInput
    );

    // 4. 非终态期间验证旧 seq 迟到帧与异流 operation_id 干扰帧一律被拒收
    let mut seq_guard = CloneStreamFrameValidator::new("op-b08-seq-check");
    seq_guard
        .accept(&CloneStreamFrame::Progress {
            operation_id: "op-b08-seq-check".to_string(),
            seq: 2,
            phase: ClonePhase::Receiving,
            percent: Some(25),
            received: Some(25),
            total: Some(100),
            message: None,
        })
        .expect("valid seq=2 progress must be accepted");
    assert_eq!(
        seq_guard.accept(&CloneStreamFrame::Progress {
            operation_id: "op-b08-seq-check".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(10),
            received: Some(10),
            total: Some(100),
            message: None,
        }),
        Err("stale_or_duplicate_seq")
    );
    assert_eq!(
        seq_guard.accept(&CloneStreamFrame::Progress {
            operation_id: "op-b08-other-stream".to_string(),
            seq: 3,
            phase: ClonePhase::Receiving,
            percent: Some(90),
            received: Some(90),
            total: Some(100),
            message: None,
        }),
        Err("wrong_operation_id")
    );
}

/// 递归采集目录下常规文件、符号链接与特殊节点的相对路径与内容/目标指纹清单（供 b09 Q11 精确文件差集校验，绝不忽略符号链接）
fn capture_dir_sha256_manifest(root: &Path, skip_dot_git: bool) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, skip_dot_git: bool, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
            .unwrap_or_else(|err| panic!("read dir '{}' for Q11 manifest: {err}", dir.display()))
            .map(|res| res.expect("read dir entry for Q11 manifest"))
            .collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            if skip_dot_git && entry.file_name() == ".git" {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .unwrap_or_else(|err| panic!("stat '{}' for Q11 manifest: {err}", path.display()));
            let rel = path
                .strip_prefix(base)
                .expect("strip manifest base root")
                .to_string_lossy()
                .replace('\\', "/");
            let is_link_or_reparse = meta.file_type().is_symlink()
                || is_symlink_or_reparse_point(&path).unwrap_or_else(|err| {
                    panic!(
                        "is_symlink_or_reparse_point '{}' for Q11 manifest: {err}",
                        path.display()
                    )
                });
            if is_link_or_reparse {
                // I-R2-P1-10：恢复 read_link 失败即显式失败，绝不用固定 "<reparse>" 占位值掩盖两个不同目标
                let target = fs::read_link(&path).unwrap_or_else(|err| {
                    panic!(
                        "read_link '{}' for Q11 manifest must not fail: {err}",
                        path.display()
                    )
                });
                out.insert(
                    rel,
                    format!("symlink:{}", target.to_string_lossy().replace('\\', "/")),
                );
            } else if meta.is_dir() {
                walk(base, &path, skip_dot_git, out);
            } else if meta.is_file() {
                let bytes = fs::read(&path).unwrap_or_else(|err| {
                    panic!("read '{}' for Q11 manifest: {err}", path.display())
                });
                out.insert(rel, format!("file:{}", compute_sha256_hex(&bytes)));
            } else {
                out.insert(rel, format!("other:{:?}", meta.file_type()));
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, skip_dot_git, &mut map);
    map
}

/// 计算两份文件哈希清单之间的差集（新增、删除或内容哈希变更的相对路径集合）
fn diff_sha256_manifests(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let mut changed = BTreeSet::new();
    for (k, v_before) in before {
        if after.get(k) != Some(v_before) {
            changed.insert(k.clone());
        }
    }
    for k in after.keys() {
        if !before.contains_key(k) {
            changed.insert(k.clone());
        }
    }
    changed
}

/// 跨平台只读权限 RAII 守卫：构造时按顺序设 `set_readonly(true)`，析构时逆序恢复 `set_readonly(false)`
struct ReadonlyPathGuard {
    paths: Vec<PathBuf>,
}

impl ReadonlyPathGuard {
    fn protect(paths: Vec<PathBuf>) -> Self {
        let mut protected = Vec::with_capacity(paths.len());
        for path in paths {
            let mut perms = fs::metadata(&path)
                .unwrap_or_else(|err| {
                    panic!("stat '{}' before set_readonly: {err}", path.display())
                })
                .permissions();
            perms.set_readonly(true);
            fs::set_permissions(&path, perms).unwrap_or_else(|err| {
                panic!("set_readonly(true) failed for '{}': {err}", path.display())
            });
            protected.push(path);
        }
        Self { paths: protected }
    }
}

impl Drop for ReadonlyPathGuard {
    fn drop(&mut self) {
        for path in self.paths.iter().rev() {
            if let Ok(meta) = fs::metadata(path) {
                let mut perms = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
        }
    }
}

/// 构造带独立全局配置与 `GIT_OPTIONAL_LOCKS=0` 的 b09 只读 Git 探针命令
fn build_b09_readonly_git_cmd(
    repo_dir: &Path,
    isolation_root: &Path,
    global_cfg: &Path,
    args: &[&str],
) -> Command {
    let mut cmd = build_isolated_git_cmd(repo_dir, isolation_root, args, true);
    for (k, v) in build_isolated_extra_envs(isolation_root, Some(global_cfg)) {
        cmd.env(k, v);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

/// 执行 b09 只读 Git 探针并断言成功（强制 `GIT_OPTIONAL_LOCKS=0` 与隔离全局配置）
fn run_b09_readonly_git_probe(
    repo_dir: &Path,
    isolation_root: &Path,
    global_cfg: &Path,
    args: &[&str],
) -> String {
    let out = build_b09_readonly_git_cmd(repo_dir, isolation_root, global_cfg, args)
        .output()
        .unwrap_or_else(|err| panic!("spawn b09 readonly git probe {args:?}: {err}"));
    assert!(
        out.status.success(),
        "b09 readonly git probe {args:?} failed in {}:\nstdout: {}\nstderr: {}",
        repo_dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// 只读探针读取指定仓库 `--local` 配置键（仅当退出码为 1 且 stderr 为空表示键不存在时返回 `None`，其余错误显式 panic）
fn read_b09_local_config_optional(
    repo_dir: &Path,
    isolation_root: &Path,
    global_cfg: &Path,
    key: &str,
) -> Option<String> {
    let out = build_b09_readonly_git_cmd(
        repo_dir,
        isolation_root,
        global_cfg,
        &["config", "--local", "--get", key],
    )
    .output()
    .unwrap_or_else(|err| panic!("spawn b09 local config probe '{key}': {err}"));
    if out.status.success() {
        return Some(
            String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        );
    }
    let stderr_str = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(1) && stderr_str.trim().is_empty() {
        return None;
    }
    panic!(
        "b09 local config probe '{key}' failed unexpectedly in {} (code={:?}):\nstdout: {}\nstderr: {}",
        repo_dir.display(),
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        stderr_str
    );
}

/// 只读探针读取指定仓库全部 `--local` 配置键映射（规范化小写键 -> 值列表，用于 Q11 完整键差集审计）
fn read_b09_local_config_map(
    repo_dir: &Path,
    isolation_root: &Path,
    global_cfg: &Path,
) -> BTreeMap<String, Vec<String>> {
    let out = build_b09_readonly_git_cmd(
        repo_dir,
        isolation_root,
        global_cfg,
        &["config", "--local", "--list", "--null"],
    )
    .output()
    .unwrap_or_else(|err| panic!("spawn b09 local config list probe: {err}"));
    assert!(
        out.status.success(),
        "git config --local --list --null failed in {} (code={:?}): {}",
        repo_dir.display(),
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for record in out.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(record);
        let (raw_key, val) = match text.split_once('\n') {
            Some((k, v)) => (k, v.to_string()),
            None => (text.as_ref(), String::new()),
        };
        map.entry(raw_key.to_ascii_lowercase())
            .or_default()
            .push(val);
    }
    map
}

/// 只读探针读取指定仓库全部 `--show-scope --show-origin --list --null` 来源映射（`(scope, origin, key) -> Vec<value>`）
fn read_b09_origin_config_map(
    repo_dir: &Path,
    isolation_root: &Path,
    global_cfg: &Path,
) -> BTreeMap<(String, String, String), Vec<String>> {
    let out = build_b09_readonly_git_cmd(
        repo_dir,
        isolation_root,
        global_cfg,
        &[
            "config",
            "--show-scope",
            "--show-origin",
            "--list",
            "--null",
        ],
    )
    .output()
    .unwrap_or_else(|err| panic!("spawn b09 origin config list probe: {err}"));
    assert!(
        out.status.success(),
        "git config --show-scope --show-origin --list --null failed in {} (code={:?}): {}",
        repo_dir.display(),
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let parts: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
    let non_empty_len = if parts.last().is_some_and(|p| p.is_empty()) {
        parts.len().saturating_sub(1)
    } else {
        parts.len()
    };
    assert_eq!(
        non_empty_len % 3,
        0,
        "git config --show-scope --show-origin --list --null must emit NUL-delimited 3-tuples, got {non_empty_len} fields"
    );
    let mut map: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
    let (chunks, remainder) = parts[..non_empty_len].as_chunks::<3>();
    assert!(remainder.is_empty());
    for chunk in chunks {
        let scope = String::from_utf8_lossy(chunk[0]).to_ascii_lowercase();
        let origin = String::from_utf8_lossy(chunk[1]).into_owned();
        let kv = String::from_utf8_lossy(chunk[2]);
        let (raw_key, val) = match kv.split_once('\n') {
            Some((k, v)) => (k, v.to_string()),
            None => (kv.as_ref(), String::new()),
        };
        map.entry((scope, origin, raw_key.to_ascii_lowercase()))
            .or_default()
            .push(val);
    }
    map
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct B09GitArgvLogEntry {
    #[allow(dead_code)]
    cwd: String,
    argv: Vec<String>,
    #[allow(dead_code)]
    optional_locks: Option<String>,
    #[serde(default)]
    inner_create_no_window: bool,
}

/// 跨平台（POSIX + Windows）编译并缓存零依赖原生 `git` / `git.exe` 审计间谍二进制字节（零平台 `#[cfg]`；Windows 内层真实 git 严格附加 `CREATE_NO_WINDOW`，I-R2-P1-13）
fn build_b09_cross_platform_git_spy_binary_bytes() -> &'static [u8] {
    static SPY_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    SPY_BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-b09-git-spy-build");
        let src_path = build_dir.path().join("b09_git_spy.rs");
        let is_windows = current_platform() == PlatformTarget::Windows;
        let out_name = if is_windows { "git.exe" } else { "git" };
        let out_path = build_dir.path().join(out_name);
        let win_ext_import = if is_windows {
            "use std::os::windows::process::CommandExt;\n"
        } else {
            ""
        };
        let win_creation_flags = if is_windows {
            "    inner_cmd.creation_flags(0x0800_0000);\n"
        } else {
            ""
        };
        let inner_cnw_lit = if is_windows { "true" } else { "false" };
        let spy_source = format!(
            r#"use std::env;
use std::fs::{{self, OpenOptions}};
use std::io::Write;
{win_ext_import}use std::process::{{Command, Stdio}};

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
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{{:04x}}", c as u32)),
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
    let real_git = lines.next().expect("real_git line").trim().to_string();
    let log_path = lines.next().expect("log_path line").trim().to_string();

    let cwd = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args_os: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let argv_json: Vec<String> = args_os.iter().map(|a| esc(&a.to_string_lossy())).collect();
    let opt_locks = env::var("GIT_OPTIONAL_LOCKS").unwrap_or_default();
    let record = format!(
        "{{{{ \"cwd\":{{}},\"argv\":[{{}}],\"optionalLocks\":{{}},\"innerCreateNoWindow\":{inner_cnw_lit}}}}}\n",
        esc(&cwd),
        argv_json.join(","),
        esc(&opt_locks),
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
{win_creation_flags}    let status = inner_cmd.status().expect("spawn real git from spy");
    std::process::exit(status.code().unwrap_or(1));
}}
"#
        );
        fs::write(&src_path, spy_source).expect("write b09_git_spy.rs");
        let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
            if current_platform() == PlatformTarget::Windows {
                OsString::from("rustc.exe")
            } else {
                OsString::from("rustc")
            }
        });
        let template_spec = build_git_command_spec(
            current_platform(),
            None,
            &[],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let compile_spec = OsCommandSpec {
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
        let out = build_std_command_os(&compile_spec)
            .output()
            .expect("invoke rustc to compile cross-platform b09 git spy");
        assert!(
            out.status.success(),
            "compiling b09 cross-platform git spy failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        fs::read(&out_path).expect("read compiled b09 git spy binary")
    })
}

/// 跨平台原生受控 `git` / `git.exe` argv 代理（零平台 `#[cfg]`）：在全部平台下拦截并记录被测代码拉起的每一次真实 `git` 进程参数
struct B09GitArgvSpy {
    _dir: ExclusiveTempDir,
    log_path: PathBuf,
    env_state: EnvFixState,
    active: bool,
}

impl B09GitArgvSpy {
    fn create() -> Self {
        let dir = ExclusiveTempDir::new_or_panic("turret-11d-b09-git-spy");
        let base_env = EnvFixState::new();
        let log_path = dir.path().join("git_argv_spy.jsonl");
        fs::write(&log_path, b"").expect("initialize b09 git argv spy log");

        let real_git_bin = base_env.resolve_git_program(None);
        let spy_bin_dir = dir.path().join("bin");
        fs::create_dir_all(&spy_bin_dir).expect("create b09 git spy bin dir");

        let exe_name = if current_platform() == PlatformTarget::Windows {
            "git.exe"
        } else {
            "git"
        };
        let wrapper_path = spy_bin_dir.join(exe_name);
        fs::write(
            &wrapper_path,
            build_b09_cross_platform_git_spy_binary_bytes(),
        )
        .expect("write native cross-platform b09 git spy binary");
        if current_platform() != PlatformTarget::Windows {
            set_executable_permissions(&wrapper_path).expect("chmod +x b09 git spy binary");
        }
        fs::write(
            spy_bin_dir.join("git_spy.cfg"),
            format!(
                "{real_git_bin}\n{}\n",
                strip_windows_verbatim_prefix(&log_path).display()
            ),
        )
        .expect("write git_spy.cfg");

        let spy_env = EnvFixState::with_prepended_path_for_test(spy_bin_dir);
        let resolved = spy_env.resolve_git_program(None);
        assert_eq!(
            Path::new(&resolved),
            wrapper_path.as_path(),
            "EnvFixState::with_prepended_path_for_test must resolve b09 native git spy binary"
        );

        Self {
            _dir: dir,
            log_path,
            env_state: spy_env,
            active: true,
        }
    }

    fn env_state(&self) -> EnvFixState {
        self.env_state.clone()
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn read_entries(&self) -> Vec<B09GitArgvLogEntry> {
        let raw = fs::read_to_string(&self.log_path).unwrap_or_default();
        raw.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                serde_json::from_str::<B09GitArgvLogEntry>(line)
                    .unwrap_or_else(|err| panic!("parse git spy jsonl '{line}': {err}"))
            })
            .collect()
    }
}

/// 从真实 `git` argv 切片中提取 `config` 子命令的写操作目标键（非写操作返回 `None`），并严格校验不存在越界作用域标志
fn audit_git_config_argv_and_extract_written_key(argv: &[String], label: &str) -> Option<String> {
    // 跳过前置全局选项（如 -C <path>, -c <k=v>, --no-optional-locks, --git-dir=... 等）定位主子命令
    let mut idx = 0usize;
    while idx < argv.len() {
        let tok = argv[idx].as_str();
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
        break;
    }
    if idx >= argv.len() || argv[idx] != "config" {
        return None;
    }

    let cfg_args = &argv[idx + 1..];
    for arg in cfg_args {
        assert!(
            !matches!(
                arg.as_str(),
                "--global"
                    | "--system"
                    | "--worktree"
                    | "--file"
                    | "-f"
                    | "--blob"
                    | "--edit"
                    | "-e"
            ) && !arg.starts_with("--file=")
                && !arg.starts_with("--blob="),
            "Q11 argv violation ({label}): forbidden scope/file flag '{arg}' in git config argv={argv:?}"
        );
    }

    let is_read_only = cfg_args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--list" | "-l" | "--get" | "--get-all" | "--get-regexp" | "--get-urlmatch"
        )
    });
    if is_read_only {
        return None;
    }

    // 凡是写/删配置调用必须显式携带 `--local`
    assert!(
        cfg_args.iter().any(|a| a == "--local"),
        "Q11 argv violation ({label}): git config write invocation missing --local: {argv:?}"
    );

    // 提取 `--` 之后或首个位置参数作为写入目标键名
    let mut pos_args: Vec<&str> = Vec::new();
    let mut after_double_dash = false;
    for arg in cfg_args {
        if after_double_dash {
            pos_args.push(arg.as_str());
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        pos_args.push(arg.as_str());
    }

    let key = pos_args.first().copied().unwrap_or_else(|| {
        panic!("Q11 argv violation ({label}): git config write missing key: {argv:?}")
    });
    let key_lower = key.to_ascii_lowercase();
    assert!(
        is_allowed_repo_identity_git_key(key),
        "Q11 argv violation ({label}): git config write touched non-allowlisted key '{key}': {argv:?}"
    );
    Some(key_lower)
}

/// 从 `RepoIdentityUpdateRequest` 提取本次请求中非 `Keep` 字段对应的白名单键集合（全小写）
fn expected_non_keep_identity_keys(req: &RepoIdentityUpdateRequest) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    if !matches!(req.user_name, StringFieldPatch::Keep) {
        keys.insert("user.name".to_string());
    }
    if !matches!(req.user_email, StringFieldPatch::Keep) {
        keys.insert("user.email".to_string());
    }
    if !matches!(req.gpg_sign, GpgSignFieldPatch::Keep) {
        keys.insert("commit.gpgsign".to_string());
    }
    keys
}

/// Q11 逐请求审计上下文：记录单次身份写入前后的真实 `git argv`、完整 `--local` 配置键差集、
/// `--show-scope --show-origin` 来源快照与含符号链接的全量文件清单差集。
struct Q11AuditContext<'a> {
    spy: &'a B09GitArgvSpy,
    work_root: &'a Path,
    global_cfg_path: &'a Path,
    system_cfg_path: &'a Path,
    app_data_dir: &'a Path,
}

#[allow(clippy::too_many_arguments)]
async fn audited_repo_set_identity(
    ctx: &Q11AuditContext<'_>,
    state: &AppState,
    target_repo_dir: &Path,
    other_repo_dir: &Path,
    req: RepoIdentityUpdateRequest,
    label: &str,
    expect_zero_config_writes: bool,
    expect_local_config_file_change: bool,
) -> Result<turret_lib::ipc::RepoIdentityUpdateResponse, AppError> {
    let allowed_keys = expected_non_keep_identity_keys(&req);
    let spy_offset_before = ctx.spy.read_entries().len();

    let local_cfg_before =
        read_b09_local_config_map(target_repo_dir, ctx.work_root, ctx.global_cfg_path);
    let origin_cfg_before =
        read_b09_origin_config_map(target_repo_dir, ctx.work_root, ctx.global_cfg_path);
    let target_wt_before = capture_dir_sha256_manifest(target_repo_dir, true);
    let target_git_before = capture_dir_sha256_manifest(&target_repo_dir.join(".git"), false);
    let other_all_before = capture_dir_sha256_manifest(other_repo_dir, false);
    let app_data_before = capture_dir_sha256_manifest(ctx.app_data_dir, false);
    let global_bytes_before = fs::read(ctx.global_cfg_path).expect("read global cfg before op");
    let system_bytes_before = fs::read(ctx.system_cfg_path).expect("read system cfg before op");

    let result = commands::repo_set_identity_in_state(state, req).await;

    let all_entries_after = ctx.spy.read_entries();
    let new_entries = &all_entries_after[spy_offset_before..];

    let local_cfg_after =
        read_b09_local_config_map(target_repo_dir, ctx.work_root, ctx.global_cfg_path);
    let origin_cfg_after =
        read_b09_origin_config_map(target_repo_dir, ctx.work_root, ctx.global_cfg_path);
    let target_wt_after = capture_dir_sha256_manifest(target_repo_dir, true);
    let target_git_after = capture_dir_sha256_manifest(&target_repo_dir.join(".git"), false);
    let other_all_after = capture_dir_sha256_manifest(other_repo_dir, false);
    let app_data_after = capture_dir_sha256_manifest(ctx.app_data_dir, false);
    let global_bytes_after = fs::read(ctx.global_cfg_path).expect("read global cfg after op");
    let system_bytes_after = fs::read(ctx.system_cfg_path).expect("read system cfg after op");

    // 1. 逐请求真实 git argv 审计（POSIX 宿主强制生效）
    if ctx.spy.is_active() {
        let mut written_keys_from_argv = BTreeSet::new();
        for entry in new_entries {
            if let Some(written_key) =
                audit_git_config_argv_and_extract_written_key(&entry.argv, label)
            {
                assert!(
                    allowed_keys.contains(&written_key),
                    "Q11 argv violation ({label}): wrote allowlisted key '{written_key}' that was Keep in request (allowed={allowed_keys:?}, argv={:?})",
                    entry.argv
                );
                written_keys_from_argv.insert(written_key);
            }
        }
        if expect_zero_config_writes {
            assert!(
                written_keys_from_argv.is_empty(),
                "Q11 argv violation ({label}): expected 0 git config write calls, observed {written_keys_from_argv:?}"
            );
        } else if !allowed_keys.is_empty() && result.as_ref().is_ok_and(|r| r.all_succeeded) {
            assert_eq!(
                written_keys_from_argv, allowed_keys,
                "Q11 argv violation ({label}): observed git config write keys must match requested non-Keep keys"
            );
        }
    }

    // 2. 完整 `--local` 配置键差集审计
    let mut changed_local_keys = BTreeSet::new();
    for (k, v_before) in &local_cfg_before {
        if local_cfg_after.get(k) != Some(v_before) {
            changed_local_keys.insert(k.clone());
        }
    }
    for k in local_cfg_after.keys() {
        if !local_cfg_before.contains_key(k) {
            changed_local_keys.insert(k.clone());
        }
    }
    if expect_zero_config_writes || !expect_local_config_file_change {
        assert!(
            changed_local_keys.is_empty(),
            "Q11 local config diff violation ({label}): expected no local key changes, got {changed_local_keys:?}"
        );
    } else {
        for key in &changed_local_keys {
            assert!(
                allowed_keys.contains(key),
                "Q11 local config diff violation ({label}): unexpected local key '{key}' changed (allowed={allowed_keys:?})"
            );
        }
    }

    // 3. `--show-scope --show-origin` 来源隔离审计（任何非 local 作用域条目及非请求键均零变动）
    let mut all_origin_keys: BTreeSet<&(String, String, String)> = BTreeSet::new();
    all_origin_keys.extend(origin_cfg_before.keys());
    all_origin_keys.extend(origin_cfg_after.keys());
    for tuple in all_origin_keys {
        if origin_cfg_before.get(tuple) != origin_cfg_after.get(tuple) {
            assert_eq!(
                tuple.0, "local",
                "Q11 scope/origin violation ({label}): non-local config entry changed: {tuple:?}"
            );
            assert!(
                allowed_keys.contains(&tuple.2),
                "Q11 scope/origin violation ({label}): unexpected local key changed: {tuple:?} (allowed={allowed_keys:?})"
            );
            assert!(
                !expect_zero_config_writes && expect_local_config_file_change,
                "Q11 scope/origin violation ({label}): unexpected config mutation on rejected/no-op op: {tuple:?}"
            );
        }
    }

    // 4. 全量文件+符号链接清单差集审计
    assert!(
        diff_sha256_manifests(&target_wt_before, &target_wt_after).is_empty(),
        "Q11 file diff violation ({label}): target worktree must not change"
    );
    let git_diff = diff_sha256_manifests(&target_git_before, &target_git_after);
    if expect_zero_config_writes || !expect_local_config_file_change {
        assert!(
            git_diff.is_empty(),
            "Q11 file diff violation ({label}): expected empty .git diff, got {git_diff:?}"
        );
    } else {
        let expected_only_config: BTreeSet<String> = ["config".to_string()].into_iter().collect();
        assert_eq!(
            git_diff, expected_only_config,
            "Q11 file diff violation ({label}): .git diff must contain strictly 'config', got {git_diff:?}"
        );
    }
    assert!(
        diff_sha256_manifests(&other_all_before, &other_all_after).is_empty(),
        "Q11 file diff violation ({label}): independent other repo must remain untouched"
    );
    assert!(
        diff_sha256_manifests(&app_data_before, &app_data_after).is_empty(),
        "Q11 file diff violation ({label}): app_data_dir must remain untouched"
    );
    assert_eq!(
        global_bytes_after, global_bytes_before,
        "Q11 violation ({label}): isolated global gitconfig must remain byte-for-byte untouched"
    );
    assert_eq!(
        system_bytes_after, system_bytes_before,
        "Q11 violation ({label}): isolated system gitconfig must remain byte-for-byte untouched"
    );

    result
}

/// Q11 逐次身份读取审计包装器：验证 `repo_get_identity_in_state` 对目标仓工作区、目标仓 `.git`、
/// 另一独立仓、应用数据目录及隔离全局/系统配置严格零修改，且真实 git argv 零配置写入调用
async fn audited_repo_get_identity(
    ctx: &Q11AuditContext<'_>,
    state: &AppState,
    target_repo_dir: &Path,
    other_repo_dir: &Path,
    req: RepoIdentityRequest,
    label: &str,
) -> Result<RepoIdentitySnapshot, AppError> {
    let spy_offset_before = ctx.spy.read_entries().len();

    let target_wt_before = capture_dir_sha256_manifest(target_repo_dir, true);
    let target_git_before = capture_dir_sha256_manifest(&target_repo_dir.join(".git"), false);
    let other_all_before = capture_dir_sha256_manifest(other_repo_dir, false);
    let app_data_before = capture_dir_sha256_manifest(ctx.app_data_dir, false);
    let global_bytes_before = fs::read(ctx.global_cfg_path).expect("read global cfg before get");
    let system_bytes_before = fs::read(ctx.system_cfg_path).expect("read system cfg before get");

    let result = commands::repo_get_identity_in_state(state, req).await;

    let all_entries_after = ctx.spy.read_entries();
    let new_entries = &all_entries_after[spy_offset_before..];
    assert!(
        ctx.spy.is_active(),
        "Q11 read argv violation ({label}): cross-platform git argv spy must always be active"
    );
    if result.is_ok() {
        assert!(
            !new_entries.is_empty(),
            "Q11 read argv violation ({label}): successful identity read must execute observable real git config invocations"
        );
        assert!(
            new_entries.iter().any(|entry| {
                entry.argv.iter().any(|a| a == "--no-optional-locks")
                    && entry.argv.iter().any(|a| a == "config")
            }),
            "Q11 read argv violation ({label}): identity read must invoke read-only git config with --no-optional-locks: {new_entries:?}"
        );
    }
    for entry in new_entries {
        assert!(
            audit_git_config_argv_and_extract_written_key(&entry.argv, label).is_none(),
            "Q11 read argv violation ({label}): identity read must never issue git config write argv: {:?}",
            entry.argv
        );
    }

    assert!(
        diff_sha256_manifests(
            &target_wt_before,
            &capture_dir_sha256_manifest(target_repo_dir, true)
        )
        .is_empty(),
        "Q11 read file diff violation ({label}): target worktree must remain byte-for-byte untouched"
    );
    assert!(
        diff_sha256_manifests(
            &target_git_before,
            &capture_dir_sha256_manifest(&target_repo_dir.join(".git"), false)
        )
        .is_empty(),
        "Q11 read file diff violation ({label}): target .git dir must remain byte-for-byte untouched"
    );
    assert!(
        diff_sha256_manifests(
            &other_all_before,
            &capture_dir_sha256_manifest(other_repo_dir, false)
        )
        .is_empty(),
        "Q11 read file diff violation ({label}): independent other repo must remain untouched"
    );
    assert!(
        diff_sha256_manifests(
            &app_data_before,
            &capture_dir_sha256_manifest(ctx.app_data_dir, false)
        )
        .is_empty(),
        "Q11 read file diff violation ({label}): app_data_dir must remain untouched"
    );
    assert_eq!(
        fs::read(ctx.global_cfg_path).expect("read global cfg after get"),
        global_bytes_before,
        "Q11 read violation ({label}): isolated global gitconfig must remain byte-for-byte untouched"
    );
    assert_eq!(
        fs::read(ctx.system_cfg_path).expect("read system cfg after get"),
        system_bytes_before,
        "Q11 read violation ({label}): isolated system gitconfig must remain byte-for-byte untouched"
    );

    result
}

/// 初始化刻意不设置本地 `user.name` / `user.email` / `commit.gpgSign` 的隔离测试仓库（仅保留初始提交）
fn init_b09_repo_without_local_identity(repo_dir: &Path, isolation_root: &Path, global_cfg: &Path) {
    fs::create_dir_all(repo_dir).expect("create b09 test repo dir");
    let iso_envs = build_isolated_extra_envs(isolation_root, Some(global_cfg));

    let run_setup = |args: &[&str]| {
        let mut cmd = build_isolated_git_cmd(repo_dir, isolation_root, args, false);
        for (k, v) in &iso_envs {
            cmd.env(k, v);
        }
        let out = cmd
            .output()
            .unwrap_or_else(|err| panic!("spawn b09 setup git {args:?}: {err}"));
        assert!(
            out.status.success(),
            "b09 setup git {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // 初始化默认 main 分支（兼容较旧 Git）
    let mut init_cmd = build_isolated_git_cmd(
        repo_dir,
        isolation_root,
        &["init", "--template=", "-b", "main"],
        false,
    );
    for (k, v) in &iso_envs {
        init_cmd.env(k, v);
    }
    let init_out = init_cmd.output().expect("spawn b09 git init");
    if !init_out.status.success() {
        run_setup(&["init", "--template="]);
        run_setup(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    }

    let hooks_dir = isolation_root.join("b09-empty-hooks");
    fs::create_dir_all(&hooks_dir).expect("create b09 empty hooks dir");
    let hooks_str = strip_windows_verbatim_prefix(&hooks_dir)
        .to_string_lossy()
        .replace('\\', "/");
    run_setup(&["config", "--local", "core.autocrlf", "false"]);
    run_setup(&["config", "--local", "tag.gpgsign", "false"]);
    run_setup(&["config", "--local", "core.hooksPath", &hooks_str]);

    fs::write(repo_dir.join("README.md"), b"# B09 Repo Seed\n").expect("write b09 seed README");
    run_setup(&["add", "--", "README.md"]);
    // 仅通过单次命令行 `-c commit.gpgSign=false` 与环境变量完成种子提交，绝不向本地 .git/config 写入身份三键
    run_setup(&[
        "-c",
        "commit.gpgSign=false",
        "commit",
        "-m",
        "chore: initial b09 seed",
    ]);

    assert_eq!(
        read_b09_local_config_optional(repo_dir, isolation_root, global_cfg, "user.name"),
        None
    );
    assert_eq!(
        read_b09_local_config_optional(repo_dir, isolation_root, global_cfg, "user.email"),
        None
    );
    assert_eq!(
        read_b09_local_config_optional(repo_dir, isolation_root, global_cfg, "commit.gpgSign"),
        None
    );
}

/// 验收用例 b08（11D.4）：
/// - 复用本地限速传输夹具与隔离 `AppState::with_data_dir`，端到端验证：
///   1) 已有非空目录拒绝克隆、原内容字节 100% 不变且无虚假登记；
///   2) 跨块进度解析、分片、`\r` 覆盖、阶段切换与未知总量不伪造百分比；
///   3) Receiving 传输中、Resolving/CheckingOut/Verifying 后期及 Delivering 完成边界分别取消：整树退出、普通取消无残留、重复取消幂等；
///   4) 外来文件注入与符号链接替换清理竞态：归属存疑保留临时目录并返回 `RetainedUncertain` 与 `retained_temp_path`，绝不误删外来文件；
///   5) 成功克隆仅在完成时登记一次（核对 `repo_manager` 与 `recents`），失败/取消不登记，迟到帧与终态后追帧一律被帧序列校验拒收。
#[test]
fn b08_clone_slow_transport_progress_cancel_cleanup_and_delivery() {
    // 场景 2：跨块进度解析、分片、\r 覆盖、阶段切换、未知总量不伪造百分比与序列守卫
    verify_b08_progress_parser_and_sequence_guard();

    let app_data_fixture = IsolatedDTrackFixture::new("b08");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let slow = SlowTransportFixture::new("11d-b08");
    let work_tmp = ExclusiveTempDir::new_or_panic("turret-11d-b08-work");
    let targets_root = work_tmp.path().join("targets");
    let ctrl_root = work_tmp.path().join("ctrl");
    fs::create_dir_all(&targets_root).expect("create b08 targets root");
    fs::create_dir_all(&ctrl_root).expect("create b08 ctrl root");

    let iso_envs = build_isolated_extra_envs(work_tmp.path(), None);
    let rt = build_b08_multi_thread_rt();

    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        state.set_git_env_overrides(iso_envs.clone());

        // ------------------------------------------------------------------
        // 场景 1：已有非空目录保护（拒绝克隆、字节 100% 不变、无虚假登记）
        // ------------------------------------------------------------------
        let existing_target = targets_root.join("existing-nonempty");
        let existing_nested = existing_target.join("nested");
        fs::create_dir_all(&existing_nested).expect("create existing non-empty nested dir");
        let sentinel_a = existing_target.join("keep.txt");
        let sentinel_b = existing_nested.join("sub.bin");
        let sentinel_a_bytes = b"B08 EXISTING NON-EMPTY SENTINEL A\n";
        let sentinel_b_bytes = b"\x00\x01\x02B08_BINARY_SENTINEL\xff";
        fs::write(&sentinel_a, sentinel_a_bytes).expect("write sentinel A");
        fs::write(&sentinel_b, sentinel_b_bytes).expect("write sentinel B");

        let existing_err = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: slow.remote_url(),
                target_path: existing_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b08-existing-nonempty".to_string(),
            },
            |_frame| {},
        )
        .await
        .expect_err("clone into existing non-empty dir must be rejected");
        assert_eq!(existing_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fs::read(&sentinel_a).expect("read sentinel A after rejected clone"),
            sentinel_a_bytes
        );
        assert_eq!(
            fs::read(&sentinel_b).expect("read sentinel B after rejected clone"),
            sentinel_b_bytes
        );
        assert!(state.repo_manager.list_open_repo_ids().is_empty());
        assert!(commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks after existing dir rejection")
            .recents
            .is_empty());
        assert_eq!(count_clone_tmp_dirs(&targets_root), 0);

        // ------------------------------------------------------------------
        // 场景 3a：Receiving 传输中取消 -> 整树退出、清理无残留、重复取消幂等、无登记
        // ------------------------------------------------------------------
        let env_state_recv = EnvFixState::new();
        let recv_pid_marker = ctrl_root.join("recv_upload_pack_pid.json");
        let recv_upload_pack = write_b08_slow_upload_pack_fixture(
            &ctrl_root.join("recv-slow-pack"),
            &env_state_recv,
            1024,
            35,
            Some(&recv_pid_marker),
        );

        let recv_target = targets_root.join("cancel-receiving");
        let recv_op_id = "op-b08-cancel-receiving".to_string();
        let recv_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let recv_frames_cb = Arc::clone(&recv_frames);
        let saw_receiving = Arc::new(AtomicBool::new(false));
        let saw_receiving_cb = Arc::clone(&saw_receiving);
        let recv_notify = Arc::new(tokio::sync::Notify::new());
        let recv_notify_cb = Arc::clone(&recv_notify);
        let repo_mgr_recv = Arc::clone(&state.repo_manager);

        let recv_req = CloneRepoRequest {
            remote_url: slow.remote_url(),
            target_path: recv_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: recv_op_id.clone(),
        };
        let recv_hooks = CloneTestHooks {
            env_state: Some(env_state_recv),
            extra_clone_args: vec![
                OsString::from("--no-local"),
                OsString::from(format!("--upload-pack={recv_upload_pack}")),
            ],
            extra_envs: iso_envs.clone(),
            ..Default::default()
        };

        let recv_task = tokio::spawn(async move {
            clone_repo_with_test_hooks(
                repo_mgr_recv.as_ref(),
                recv_req,
                move |frame| {
                    let is_receiving_with_pct = matches!(
                        frame,
                        CloneStreamFrame::Progress {
                            phase: ClonePhase::Receiving,
                            percent: Some(p),
                            received: Some(r),
                            total: Some(t),
                            ..
                        } if p <= 100 && t > 0 && r <= t
                    );
                    recv_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                    if is_receiving_with_pct && !saw_receiving_cb.swap(true, Ordering::SeqCst) {
                        recv_notify_cb.notify_one();
                    }
                },
                recv_hooks,
            )
            .await
        });

        if !saw_receiving.load(Ordering::SeqCst) {
            tokio::time::timeout(Duration::from_secs(15), recv_notify.notified())
                .await
                .expect("timed out waiting for Receiving phase frame in b08");
        }
        assert!(saw_receiving.load(Ordering::SeqCst));

        let recv_cancel_first = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: recv_op_id.clone(),
        })
        .await
        .expect("first cancel during Receiving must succeed");
        assert_eq!(recv_cancel_first.operation_id, recv_op_id);
        assert!(recv_cancel_first.accepted);
        assert!(!recv_cancel_first.already_terminal);
        assert_eq!(
            recv_cancel_first.cleanup_status,
            CloneCleanupStatus::Cleaned
        );
        assert!(recv_cancel_first.retained_temp_path.is_none());

        // 重复取消必须幂等且保持原清理状态
        let recv_cancel_repeat = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: recv_op_id.clone(),
        })
        .await
        .expect("duplicate cancel after Receiving cancel must be idempotent");
        assert_eq!(recv_cancel_repeat.operation_id, recv_op_id);
        assert!(!recv_cancel_repeat.accepted);
        assert!(recv_cancel_repeat.already_terminal);
        assert_eq!(
            recv_cancel_repeat.cleanup_status,
            CloneCleanupStatus::Cleaned
        );
        assert!(recv_cancel_repeat.retained_temp_path.is_none());

        let recv_resp = recv_task
            .await
            .expect("join Receiving cancel clone task")
            .expect("cancelled clone returns structured Cancelled response");
        assert_eq!(recv_resp.terminal_kind, CloneTerminalKind::Cancelled);
        assert!(recv_resp.repo_id.is_none());
        assert!(recv_resp.worktree_path.is_none());
        assert_eq!(recv_resp.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(recv_resp.retained_temp_path.is_none());
        assert!(!recv_target.exists());
        assert_eq!(count_clone_tmp_dirs(&targets_root), 0);

        let captured_recv = recv_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ = assert_clone_stream_invariants(
            &captured_recv,
            &recv_op_id,
            CloneTerminalKind::Cancelled,
        );
        assert!(
            captured_recv.iter().any(|f| matches!(
                f,
                CloneStreamFrame::Progress {
                    phase: ClonePhase::Receiving,
                    percent: Some(p),
                    received: Some(r),
                    total: Some(t),
                    ..
                } if *p <= 100 && *t > 0 && *r <= *t
            )),
            "Receiving cancel stream must observe real percent/received/total progress frame: {captured_recv:?}"
        );
        assert!(captured_recv.iter().any(|f| matches!(
            f,
            CloneStreamFrame::Progress {
                phase: ClonePhase::CleaningUp,
                ..
            }
        )));

        // 核验限速 upload-pack 包装器与子进程均已彻底退出（零残留进程）
        let pid_bytes = fs::read(&recv_pid_marker).expect("read upload-pack pid marker");
        let pid_info: B08UploadPackPidMarker =
            serde_json::from_slice(&pid_bytes).expect("parse upload-pack pid marker");
        let reap_deadline = Instant::now() + Duration::from_secs(2);
        while (is_process_alive(pid_info.wrapper_pid) || is_process_alive(pid_info.upload_pack_pid))
            && Instant::now() < reap_deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !is_process_alive(pid_info.wrapper_pid),
            "cancelled slow upload-pack wrapper pid {} must exit",
            pid_info.wrapper_pid
        );
        assert!(
            !is_process_alive(pid_info.upload_pack_pid),
            "cancelled git upload-pack pid {} must exit",
            pid_info.upload_pack_pid
        );
        assert!(state.repo_manager.list_open_repo_ids().is_empty());

        // ------------------------------------------------------------------
        // 场景 3d（D-R1-P1-10）：真实 Resolving 阶段中途取消（真实深层 Delta 裸仓 + 真实 percent/received/total）
        // ------------------------------------------------------------------
        {
            let (_delta_bare_dir, delta_remote_url) =
                create_b08_heavy_delta_bare_repo(&ctrl_root, work_tmp.path());
            let resolving_target = targets_root.join("cancel-real-resolving");
            let resolving_op_id = "op-b08-cancel-real-resolving".to_string();
            let resolving_frames: Arc<Mutex<Vec<CloneStreamFrame>>> =
                Arc::new(Mutex::new(Vec::new()));
            let resolving_frames_cb = Arc::clone(&resolving_frames);
            let saw_resolving = Arc::new(AtomicBool::new(false));
            let saw_resolving_cb = Arc::clone(&saw_resolving);
            let resolving_notify = Arc::new(tokio::sync::Notify::new());
            let resolving_notify_cb = Arc::clone(&resolving_notify);
            let repo_mgr_res = Arc::clone(&state.repo_manager);

            let mut resolving_envs = iso_envs.clone();
            resolving_envs.push((OsString::from("GIT_CONFIG_COUNT"), OsString::from("2")));
            resolving_envs.push((
                OsString::from("GIT_CONFIG_KEY_0"),
                OsString::from("pack.threads"),
            ));
            resolving_envs.push((OsString::from("GIT_CONFIG_VALUE_0"), OsString::from("1")));
            resolving_envs.push((
                OsString::from("GIT_CONFIG_KEY_1"),
                OsString::from("core.deltaBaseCacheLimit"),
            ));
            resolving_envs.push((OsString::from("GIT_CONFIG_VALUE_1"), OsString::from("1m")));

            let resolving_req = CloneRepoRequest {
                remote_url: delta_remote_url,
                target_path: resolving_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: resolving_op_id.clone(),
            };
            let resolving_hooks = CloneTestHooks {
                extra_clone_args: vec![OsString::from("--no-local")],
                extra_envs: resolving_envs,
                ..Default::default()
            };

            let resolving_task = tokio::spawn(async move {
                clone_repo_with_test_hooks(
                    repo_mgr_res.as_ref(),
                    resolving_req,
                    move |frame| {
                        let is_resolving_with_pct = matches!(
                            frame,
                            CloneStreamFrame::Progress {
                                phase: ClonePhase::Resolving,
                                percent: Some(p),
                                received: Some(r),
                                total: Some(t),
                                ..
                            } if p <= 100 && t > 0 && r <= t
                        );
                        resolving_frames_cb
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(frame);
                        if is_resolving_with_pct
                            && !saw_resolving_cb.swap(true, Ordering::SeqCst)
                        {
                            resolving_notify_cb.notify_one();
                        }
                    },
                    resolving_hooks,
                )
                .await
            });

            if !saw_resolving.load(Ordering::SeqCst) {
                tokio::time::timeout(Duration::from_secs(20), resolving_notify.notified())
                    .await
                    .expect("timed out waiting for real Resolving deltas progress frame in b08");
            }
            assert!(saw_resolving.load(Ordering::SeqCst));

            let res_cancel_resp = commands::repo_clone_cancel(CloneCancelRequest {
                operation_id: resolving_op_id.clone(),
            })
            .await
            .expect("cancel during real Resolving phase must succeed");
            assert_eq!(res_cancel_resp.operation_id, resolving_op_id);
            assert!(res_cancel_resp.accepted);
            assert!(!res_cancel_resp.already_terminal);
            assert_eq!(res_cancel_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(res_cancel_resp.retained_temp_path.is_none());

            let res_clone_resp = resolving_task
                .await
                .expect("join real Resolving cancel clone task")
                .expect("real Resolving cancelled clone must return Cancelled");
            assert_eq!(res_clone_resp.terminal_kind, CloneTerminalKind::Cancelled);
            assert!(res_clone_resp.repo_id.is_none());
            assert!(res_clone_resp.worktree_path.is_none());
            assert_eq!(res_clone_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(res_clone_resp.retained_temp_path.is_none());
            assert!(!resolving_target.exists());
            assert_eq!(count_clone_tmp_dirs(&targets_root), 0);

            let captured_res = resolving_frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let _ = assert_clone_stream_invariants(
                &captured_res,
                &resolving_op_id,
                CloneTerminalKind::Cancelled,
            );
            assert!(
                captured_res.iter().any(|f| matches!(
                    f,
                    CloneStreamFrame::Progress {
                        phase: ClonePhase::Receiving,
                        percent: Some(p),
                        received: Some(r),
                        total: Some(t),
                        ..
                    } if *p <= 100 && *t > 0 && *r <= *t
                )),
                "real Resolving cancel stream must observe real Receiving percent/received/total: {captured_res:?}"
            );
            assert!(
                captured_res.iter().any(|f| matches!(
                    f,
                    CloneStreamFrame::Progress {
                        phase: ClonePhase::Resolving,
                        percent: Some(p),
                        received: Some(r),
                        total: Some(t),
                        ..
                    } if *p <= 100 && *t > 0 && *r <= *t
                )),
                "real Resolving cancel stream must observe real Resolving percent/received/total: {captured_res:?}"
            );
            assert!(
                !captured_res.iter().any(|f| matches!(
                    f,
                    CloneStreamFrame::Progress {
                        phase: ClonePhase::Delivering,
                        ..
                    }
                )),
                "real Resolving cancel must abort before Delivering: {captured_res:?}"
            );
            assert!(state.repo_manager.list_open_repo_ids().is_empty());
        }

        // ------------------------------------------------------------------
        // 场景 3b：校验后期（Verifying）取消（保留 after_verify_start_hook 并以确定性 Cancelling 信号放行屏障）
        // ------------------------------------------------------------------
        // 通过 after_verify_start_hook 在传输后 Verifying 阶段设立确定性屏障，避免在 stderr 消费回调内同步阻塞导致管道 EOF 观测被阻断
        let late_target = targets_root.join("cancel-post-transfer");
        let late_op_id = "op-b08-cancel-post-transfer".to_string();
        let late_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let late_frames_cb = Arc::clone(&late_frames);
        let (late_entered_tx, late_entered_rx) = mpsc::channel::<ClonePhase>();
        let (late_release_tx, late_release_rx) = mpsc::channel::<()>();
        let repo_mgr_late = Arc::clone(&state.repo_manager);

        let late_req = CloneRepoRequest {
            remote_url: slow.remote_url(),
            target_path: late_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: late_op_id.clone(),
        };
        let late_hooks = CloneTestHooks {
            extra_clone_args: vec![OsString::from("--no-local")],
            extra_envs: iso_envs.clone(),
            after_verify_start_hook: Some(Box::new(move || {
                let _ = late_entered_tx.send(ClonePhase::Verifying);
                let _ = late_release_rx.recv_timeout(Duration::from_secs(10));
            })),
            ..Default::default()
        };

        let late_task = tokio::spawn(async move {
            clone_repo_with_test_hooks(
                repo_mgr_late.as_ref(),
                late_req,
                move |frame| {
                    late_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                },
                late_hooks,
            )
            .await
        });

        let observed_late_phase = tokio::task::spawn_blocking(move || {
            late_entered_rx.recv_timeout(Duration::from_secs(15))
        })
        .await
        .expect("join post-transfer phase wait")
        .expect("timed out waiting for Resolving/CheckingOut/Verifying phase");
        assert!(matches!(
            observed_late_phase,
            ClonePhase::Resolving | ClonePhase::CheckingOut | ClonePhase::Verifying
        ));

        let late_cancel_op = late_op_id.clone();
        let late_cancel_task = tokio::spawn(async move {
            commands::repo_clone_cancel(CloneCancelRequest {
                operation_id: late_cancel_op,
            })
            .await
        });
        // 通过生产 Cancelling 状态通知信号确定性等待取消请求写入注册表，再放行 Verifying 屏障（零 sleep 竞态）
        let entered_cancelling = tokio::time::timeout(
            Duration::from_secs(5),
            wait_for_clone_cancelling(&late_op_id),
        )
        .await
        .expect("timed out waiting for clone Cancelling state signal in b08 3b");
        assert!(
            entered_cancelling,
            "clone operation must enter Cancelling before releasing Verifying barrier"
        );
        let _ = late_release_tx.send(());

        let late_cancel_resp = late_cancel_task
            .await
            .expect("join post-transfer cancel task")
            .expect("post-transfer cancel must succeed");
        assert!(late_cancel_resp.accepted);
        assert!(!late_cancel_resp.already_terminal);
        assert_eq!(late_cancel_resp.cleanup_status, CloneCleanupStatus::Cleaned);

        let late_resp = late_task
            .await
            .expect("join post-transfer clone task")
            .expect("post-transfer cancelled clone must return Cancelled");
        assert_eq!(late_resp.terminal_kind, CloneTerminalKind::Cancelled);
        assert!(late_resp.repo_id.is_none());
        assert_eq!(late_resp.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(!late_target.exists());
        assert_eq!(count_clone_tmp_dirs(&targets_root), 0);
        let captured_late = late_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ = assert_clone_stream_invariants(
            &captured_late,
            &late_op_id,
            CloneTerminalKind::Cancelled,
        );
        assert!(captured_late.iter().any(|f| matches!(
            f,
            CloneStreamFrame::Progress {
                phase: ClonePhase::Verifying,
                ..
            }
        )));
        assert!(state.repo_manager.list_open_repo_ids().is_empty());

        // ------------------------------------------------------------------
        // 场景 3c：完成边界（Delivering 阶段）取消 -> 拒收取消并完成交付
        // ------------------------------------------------------------------
        let deliver_target = targets_root.join("cancel-delivering-boundary");
        let deliver_op_id = "op-b08-cancel-delivering".to_string();
        let deliver_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let deliver_frames_cb = Arc::clone(&deliver_frames);
        let (entered_deliver_tx, entered_deliver_rx) = mpsc::channel::<()>();
        let (release_deliver_tx, release_deliver_rx) = mpsc::channel::<()>();
        let repo_mgr_deliver = Arc::clone(&state.repo_manager);

        let deliver_req = CloneRepoRequest {
            remote_url: slow.remote_url(),
            target_path: deliver_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: deliver_op_id.clone(),
        };
        let deliver_hooks = CloneTestHooks {
            extra_envs: iso_envs.clone(),
            before_deliver_hook: Some(Box::new(move |_target: &Path| {
                let _ = entered_deliver_tx.send(());
                let _ = release_deliver_rx.recv_timeout(Duration::from_secs(10));
            })),
            ..Default::default()
        };

        let deliver_task = tokio::spawn(async move {
            clone_repo_with_test_hooks(
                repo_mgr_deliver.as_ref(),
                deliver_req,
                move |frame| {
                    deliver_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                },
                deliver_hooks,
            )
            .await
        });

        tokio::task::spawn_blocking(move || {
            entered_deliver_rx.recv_timeout(Duration::from_secs(15))
        })
        .await
        .expect("join delivering barrier wait")
        .expect("timed out waiting for Delivering phase");

        let deliver_cancel = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: deliver_op_id.clone(),
        })
        .await
        .expect("cancel during Delivering must return structured refusal");
        assert!(!deliver_cancel.accepted);
        assert!(deliver_cancel.already_terminal);
        assert_eq!(deliver_cancel.cleanup_status, CloneCleanupStatus::NotNeeded);

        let _ = release_deliver_tx.send(());
        let deliver_resp = deliver_task
            .await
            .expect("join delivering clone task")
            .expect("delivering clone must finish cleanly");
        assert_eq!(deliver_resp.terminal_kind, CloneTerminalKind::Completed);
        let delivered_repo_id = deliver_resp
            .repo_id
            .clone()
            .expect("delivering clone completed must return repo_id");
        assert_eq!(
            run_readonly_git_probe(&deliver_target, work_tmp.path(), &["rev-parse", "HEAD"]),
            slow.remote_head_oid()
        );
        let captured_deliver = deliver_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ = assert_clone_stream_invariants(
            &captured_deliver,
            &deliver_op_id,
            CloneTerminalKind::Completed,
        );
        assert!(captured_deliver.iter().any(|f| matches!(
            f,
            CloneStreamFrame::Progress {
                phase: ClonePhase::Delivering,
                ..
            }
        )));
        assert!(commands::repo_close_in_state(&state, delivered_repo_id)
            .await
            .expect("close delivering-boundary cloned repo"));

        // ------------------------------------------------------------------
        // 场景 4a：清理竞态（外来文件注入）-> RetainedUncertain + retained_temp_path，绝不误删外来文件
        // ------------------------------------------------------------------
        let env_state_foreign = EnvFixState::new();
        let foreign_upload_pack = write_b08_slow_upload_pack_fixture(
            &ctrl_root.join("foreign-slow-pack"),
            &env_state_foreign,
            1024,
            35,
            None,
        );
        let foreign_target = targets_root.join("cancel-foreign-injection");
        let foreign_op_id = "op-b08-cancel-foreign".to_string();
        let foreign_bytes = b"FOREIGN USER ARTIFACT MUST NEVER BE DELETED\n";
        let injected_foreign_path: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let injected_foreign_cb = Arc::clone(&injected_foreign_path);
        let foreign_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let foreign_frames_cb = Arc::clone(&foreign_frames);
        let saw_foreign_recv = Arc::new(AtomicBool::new(false));
        let saw_foreign_recv_cb = Arc::clone(&saw_foreign_recv);
        let foreign_notify = Arc::new(tokio::sync::Notify::new());
        let foreign_notify_cb = Arc::clone(&foreign_notify);
        let repo_mgr_foreign = Arc::clone(&state.repo_manager);

        let foreign_req = CloneRepoRequest {
            remote_url: slow.remote_url(),
            target_path: foreign_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: foreign_op_id.clone(),
        };
        let foreign_hooks = CloneTestHooks {
            env_state: Some(env_state_foreign),
            extra_clone_args: vec![
                OsString::from("--no-local"),
                OsString::from(format!("--upload-pack={foreign_upload_pack}")),
            ],
            extra_envs: iso_envs.clone(),
            before_cleanup_hook: Some(Box::new(move |staging_dir: &Path| {
                let foreign_file = staging_dir.join("foreign_user_note.txt");
                fs::write(&foreign_file, foreign_bytes)
                    .expect("inject foreign file before cleanup");
                *injected_foreign_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(foreign_file);
            })),
            ..Default::default()
        };

        let foreign_task = tokio::spawn(async move {
            clone_repo_with_test_hooks(
                repo_mgr_foreign.as_ref(),
                foreign_req,
                move |frame| {
                    let is_recv = matches!(
                        frame,
                        CloneStreamFrame::Progress {
                            phase: ClonePhase::Receiving,
                            ..
                        }
                    );
                    foreign_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                    if is_recv && !saw_foreign_recv_cb.swap(true, Ordering::SeqCst) {
                        foreign_notify_cb.notify_one();
                    }
                },
                foreign_hooks,
            )
            .await
        });

        if !saw_foreign_recv.load(Ordering::SeqCst) {
            tokio::time::timeout(Duration::from_secs(15), foreign_notify.notified())
                .await
                .expect("timed out waiting for foreign-race Receiving phase");
        }
        let foreign_cancel = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: foreign_op_id.clone(),
        })
        .await
        .expect("cancel with injected foreign file must succeed");
        assert!(foreign_cancel.accepted);
        assert_eq!(
            foreign_cancel.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        assert!(foreign_cancel.retained_temp_path.is_some());

        let foreign_resp = foreign_task
            .await
            .expect("join foreign-race clone task")
            .expect("foreign-race clone must return Cancelled(RetainedUncertain)");
        assert_eq!(foreign_resp.terminal_kind, CloneTerminalKind::Cancelled);
        assert_eq!(
            foreign_resp.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        assert!(foreign_resp.retained_temp_path.is_some());
        assert!(foreign_resp.repo_id.is_none());
        assert!(!foreign_target.exists());

        let retained_foreign_file = injected_foreign_path
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .expect("before_cleanup_hook must have injected foreign file");
        assert_eq!(
            fs::read(&retained_foreign_file)
                .expect("foreign file inside retained staging dir must remain intact"),
            foreign_bytes
        );
        let captured_foreign = foreign_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ = assert_clone_stream_invariants(
            &captured_foreign,
            &foreign_op_id,
            CloneTerminalKind::Cancelled,
        );
        assert!(matches!(
            captured_foreign.last(),
            Some(CloneStreamFrame::Cancelled {
                cleanup_status: CloneCleanupStatus::RetainedUncertain,
                retained_temp_path: Some(_),
                ..
            })
        ));

        // ------------------------------------------------------------------
        // 场景 4b（D-R1-P1-11）：清理竞态（真实符号链接替换暂存目录）-> 强证明钩子执行、节点变化、链接目标与保留路径
        // ------------------------------------------------------------------
        let outside_protected_dir = work_tmp.path().join("outside-protected-target");
        fs::create_dir_all(&outside_protected_dir).expect("create outside protected dir");
        let precious_outside_file = outside_protected_dir.join("precious_outside.txt");
        let precious_outside_bytes = b"OUTSIDE SYMLINK TARGET MUST STAY UNTOUCHED\n";
        fs::write(&precious_outside_file, precious_outside_bytes)
            .expect("write precious outside sentinel");

        let env_state_sym = EnvFixState::new();
        let sym_upload_pack = write_b08_slow_upload_pack_fixture(
            &ctrl_root.join("sym-slow-pack"),
            &env_state_sym,
            1024,
            35,
            None,
        );
        let sym_target = targets_root.join("cancel-symlink-swap");
        let sym_op_id = "op-b08-cancel-symlink".to_string();
        let sym_hook_executed = Arc::new(AtomicBool::new(false));
        let sym_hook_executed_cb = Arc::clone(&sym_hook_executed);
        let sym_created_flag = Arc::new(AtomicBool::new(false));
        let sym_created_flag_cb = Arc::clone(&sym_created_flag);
        let sym_before_ident: Arc<Mutex<Option<FileIdentity>>> = Arc::new(Mutex::new(None));
        let sym_before_ident_cb = Arc::clone(&sym_before_ident);
        let sym_after_ident: Arc<Mutex<Option<FileIdentity>>> = Arc::new(Mutex::new(None));
        let sym_after_ident_cb = Arc::clone(&sym_after_ident);
        let swapped_link_path: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let swapped_link_cb = Arc::clone(&swapped_link_path);
        let moved_aside_root = work_tmp.path().join("moved-aside-staging");
        let outside_dir_for_hook = outside_protected_dir.clone();
        let env_for_sym_hook = env_state_sym.clone();
        let sym_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let sym_frames_cb = Arc::clone(&sym_frames);
        let saw_sym_recv = Arc::new(AtomicBool::new(false));
        let saw_sym_recv_cb = Arc::clone(&saw_sym_recv);
        let sym_notify = Arc::new(tokio::sync::Notify::new());
        let sym_notify_cb = Arc::clone(&sym_notify);
        let repo_mgr_sym = Arc::clone(&state.repo_manager);

        let sym_req = CloneRepoRequest {
            remote_url: slow.remote_url(),
            target_path: sym_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: sym_op_id.clone(),
        };
        let sym_hooks = CloneTestHooks {
            env_state: Some(env_state_sym),
            extra_clone_args: vec![
                OsString::from("--no-local"),
                OsString::from(format!("--upload-pack={sym_upload_pack}")),
            ],
            extra_envs: iso_envs.clone(),
            before_cleanup_hook: Some(Box::new(move |staging_dir: &Path| {
                let id_before = symlink_file_identity(staging_dir)
                    .expect("record staging FileIdentity before symlink swap");
                *sym_before_ident_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id_before);

                fs::rename(staging_dir, &moved_aside_root)
                    .expect("move staging dir aside before symlink replacement");
                let _ = &env_for_sym_hook;
                create_dir_reparse_strict_for_test(&outside_dir_for_hook, staging_dir);
                sym_created_flag_cb.store(true, Ordering::SeqCst);

                let id_after = symlink_file_identity(staging_dir)
                    .expect("record replaced FileIdentity after symlink swap");
                *sym_after_ident_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id_after);
                *swapped_link_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(staging_dir.to_path_buf());
                sym_hook_executed_cb.store(true, Ordering::SeqCst);
            })),
            ..Default::default()
        };

        let sym_task = tokio::spawn(async move {
            clone_repo_with_test_hooks(
                repo_mgr_sym.as_ref(),
                sym_req,
                move |frame| {
                    let is_recv = matches!(
                        frame,
                        CloneStreamFrame::Progress {
                            phase: ClonePhase::Receiving,
                            ..
                        }
                    );
                    sym_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                    if is_recv && !saw_sym_recv_cb.swap(true, Ordering::SeqCst) {
                        sym_notify_cb.notify_one();
                    }
                },
                sym_hooks,
            )
            .await
        });

        if !saw_sym_recv.load(Ordering::SeqCst) {
            tokio::time::timeout(Duration::from_secs(15), sym_notify.notified())
                .await
                .expect("timed out waiting for symlink-race Receiving phase");
        }
        let sym_cancel = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: sym_op_id.clone(),
        })
        .await
        .expect("cancel with symlink-swapped staging dir must succeed");
        assert!(sym_cancel.accepted);
        assert_eq!(
            sym_cancel.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        assert!(sym_cancel.retained_temp_path.is_some());

        let sym_resp = sym_task
            .await
            .expect("join symlink-race clone task")
            .expect("symlink-race clone must return Cancelled(RetainedUncertain)");
        assert_eq!(sym_resp.terminal_kind, CloneTerminalKind::Cancelled);
        assert_eq!(
            sym_resp.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        assert!(sym_resp.retained_temp_path.is_some());
        assert!(sym_resp.repo_id.is_none());
        assert!(!sym_target.exists());

        // 强制举证：钩子确已执行、节点身份发生真实变更、保留路径准确对应被替换目录、真实符号链接指向受保护外部目录且外部哨兵完好
        assert!(
            sym_hook_executed.load(Ordering::SeqCst),
            "before_cleanup_hook for symlink swap MUST have executed (cannot pass via early skip)"
        );
        let recorded_sym_link = swapped_link_path
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .expect("swapped staging symlink path must be recorded");
        let recorded_before_id = (*sym_before_ident
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
        .expect("staging FileIdentity before swap must be recorded");
        let recorded_after_id = (*sym_after_ident
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
        .expect("staging FileIdentity after swap must be recorded");
        assert_ne!(
            recorded_before_id, recorded_after_id,
            "replaced staging path must have a distinct FileIdentity"
        );
        let expected_retained_norm = normalize_os_path(
            &strip_windows_verbatim_prefix(&recorded_sym_link).to_string_lossy(),
            current_platform(),
        )
        .git_path;
        let actual_cancel_retained_norm = normalize_os_path(
            &strip_windows_verbatim_prefix(Path::new(
                sym_cancel
                    .retained_temp_path
                    .as_deref()
                    .expect("sym_cancel retained_temp_path"),
            ))
            .to_string_lossy(),
            current_platform(),
        )
        .git_path;
        let actual_resp_retained_norm = normalize_os_path(
            &strip_windows_verbatim_prefix(Path::new(
                sym_resp
                    .retained_temp_path
                    .as_deref()
                    .expect("sym_resp retained_temp_path"),
            ))
            .to_string_lossy(),
            current_platform(),
        )
        .git_path;
        assert_eq!(actual_cancel_retained_norm, expected_retained_norm);
        assert_eq!(actual_resp_retained_norm, expected_retained_norm);

        assert!(
            sym_created_flag.load(Ordering::SeqCst),
            "symlink/reparse swap must always execute without platform skip"
        );
        let link_meta = fs::symlink_metadata(&recorded_sym_link)
            .expect("replaced symlink/reparse itself must remain retained after RetainedUncertain");
        assert!(
            link_meta.file_type().is_symlink()
                || is_symlink_or_reparse_point(&recorded_sym_link).unwrap_or_else(|err| {
                    panic!(
                        "is_symlink_or_reparse_point failed on retained staging link '{}': {err}",
                        recorded_sym_link.display()
                    )
                }),
            "retained staging path must still be a real symlink or Windows reparse point"
        );
        // I-R2-P1-10：恢复 read_link 失败即显式失败（移除条件跳过 if let Ok）
        let link_target = fs::read_link(&recorded_sym_link)
            .expect("retained staging symlink/reparse must be readable via read_link");
        assert_eq!(
            fs::canonicalize(&link_target).expect("canonicalize link target"),
            fs::canonicalize(&outside_protected_dir).expect("canonicalize outside_protected_dir"),
            "retained staging symlink/reparse must point to outside_protected_dir"
        );
        assert_eq!(
            fs::read(&precious_outside_file)
                .expect("outside protected file behind symlink must remain 100% untouched"),
            precious_outside_bytes
        );

        let captured_sym = sym_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ =
            assert_clone_stream_invariants(&captured_sym, &sym_op_id, CloneTerminalKind::Cancelled);

        // 移除测试制造的符号链接/重解析点本身（不跟随目标），避免后续清理干扰
        let link_meta_cleanup =
            fs::symlink_metadata(&recorded_sym_link).expect("stat recorded symlink before cleanup");
        if link_meta_cleanup.file_type().is_symlink()
            || is_symlink_or_reparse_point(&recorded_sym_link).unwrap_or(false)
        {
            fs::remove_file(&recorded_sym_link)
                .or_else(|_| fs::remove_dir(&recorded_sym_link))
                .expect("remove test staging symlink/reparse without following target");
        } else {
            fs::remove_dir_all(&recorded_sym_link).expect("remove test fallback replacement dir");
        }

        // ------------------------------------------------------------------
        // 场景 4c（D-R1-P1-11）：独立验收普通异节点目录替换 -> RetainedUncertain 且替换目录与哨兵完整保留
        // ------------------------------------------------------------------
        {
            let env_state_plain = EnvFixState::new();
            let plain_upload_pack = write_b08_slow_upload_pack_fixture(
                &ctrl_root.join("plain-swap-slow-pack"),
                &env_state_plain,
                1024,
                35,
                None,
            );
            let plain_target = targets_root.join("cancel-plain-dir-swap");
            let plain_op_id = "op-b08-cancel-plain-swap".to_string();
            let plain_sentinel_bytes = b"PLAIN DIFFERENT-INODE DIRECTORY SENTINEL MUST SURVIVE\n";
            let plain_hook_executed = Arc::new(AtomicBool::new(false));
            let plain_hook_executed_cb = Arc::clone(&plain_hook_executed);
            let plain_before_id: Arc<Mutex<Option<FileIdentity>>> = Arc::new(Mutex::new(None));
            let plain_before_id_cb = Arc::clone(&plain_before_id);
            let plain_after_id: Arc<Mutex<Option<FileIdentity>>> = Arc::new(Mutex::new(None));
            let plain_after_id_cb = Arc::clone(&plain_after_id);
            let plain_staging_recorded: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
            let plain_staging_recorded_cb = Arc::clone(&plain_staging_recorded);
            let moved_aside_plain = work_tmp.path().join("moved-aside-plain-staging");
            let plain_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
            let plain_frames_cb = Arc::clone(&plain_frames);
            let saw_plain_recv = Arc::new(AtomicBool::new(false));
            let saw_plain_recv_cb = Arc::clone(&saw_plain_recv);
            let plain_notify = Arc::new(tokio::sync::Notify::new());
            let plain_notify_cb = Arc::clone(&plain_notify);
            let repo_mgr_plain = Arc::clone(&state.repo_manager);

            let plain_req = CloneRepoRequest {
                remote_url: slow.remote_url(),
                target_path: plain_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: plain_op_id.clone(),
            };
            let plain_hooks = CloneTestHooks {
                env_state: Some(env_state_plain),
                extra_clone_args: vec![
                    OsString::from("--no-local"),
                    OsString::from(format!("--upload-pack={plain_upload_pack}")),
                ],
                extra_envs: iso_envs.clone(),
                before_cleanup_hook: Some(Box::new(move |staging_dir: &Path| {
                    let before = symlink_file_identity(staging_dir)
                        .expect("record FileIdentity before plain dir swap");
                    *plain_before_id_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(before);
                    fs::rename(staging_dir, &moved_aside_plain)
                        .expect("move staging dir aside before plain dir replacement");
                    fs::create_dir_all(staging_dir).expect("create plain replacement dir");
                    fs::write(
                        staging_dir.join("plain_replacement_sentinel.txt"),
                        plain_sentinel_bytes,
                    )
                    .expect("write plain replacement sentinel");
                    let after = symlink_file_identity(staging_dir)
                        .expect("record FileIdentity after plain dir swap");
                    *plain_after_id_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(after);
                    *plain_staging_recorded_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(staging_dir.to_path_buf());
                    plain_hook_executed_cb.store(true, Ordering::SeqCst);
                })),
                ..Default::default()
            };

            let plain_task = tokio::spawn(async move {
                clone_repo_with_test_hooks(
                    repo_mgr_plain.as_ref(),
                    plain_req,
                    move |frame| {
                        let is_recv = matches!(
                            frame,
                            CloneStreamFrame::Progress {
                                phase: ClonePhase::Receiving,
                                ..
                            }
                        );
                        plain_frames_cb
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(frame);
                        if is_recv && !saw_plain_recv_cb.swap(true, Ordering::SeqCst) {
                            plain_notify_cb.notify_one();
                        }
                    },
                    plain_hooks,
                )
                .await
            });

            if !saw_plain_recv.load(Ordering::SeqCst) {
                tokio::time::timeout(Duration::from_secs(15), plain_notify.notified())
                    .await
                    .expect("timed out waiting for plain-swap Receiving phase");
            }
            let plain_cancel = commands::repo_clone_cancel(CloneCancelRequest {
                operation_id: plain_op_id.clone(),
            })
            .await
            .expect("cancel with plain different-inode dir swap must succeed");
            assert!(plain_cancel.accepted);
            assert_eq!(
                plain_cancel.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );

            let plain_resp = plain_task
                .await
                .expect("join plain-swap clone task")
                .expect("plain-swap clone must return Cancelled(RetainedUncertain)");
            assert_eq!(plain_resp.terminal_kind, CloneTerminalKind::Cancelled);
            assert_eq!(
                plain_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            assert!(plain_resp.repo_id.is_none());
            assert!(!plain_target.exists());
            assert!(
                plain_hook_executed.load(Ordering::SeqCst),
                "before_cleanup_hook for plain dir swap MUST have executed"
            );
            let plain_dir = plain_staging_recorded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
                .expect("plain swapped staging path must be recorded");
            assert_ne!(
                (*plain_before_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner))
                .expect("plain before id"),
                (*plain_after_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner))
                .expect("plain after id"),
                "plain replacement directory must have distinct FileIdentity"
            );
            let plain_meta =
                fs::symlink_metadata(&plain_dir).expect("plain replacement dir must remain");
            assert!(plain_meta.is_dir() && !plain_meta.file_type().is_symlink());
            assert_eq!(
                normalize_os_path(
                    &strip_windows_verbatim_prefix(Path::new(
                        plain_resp
                            .retained_temp_path
                            .as_deref()
                            .expect("plain_resp retained_temp_path"),
                    ))
                    .to_string_lossy(),
                    current_platform(),
                )
                .git_path,
                normalize_os_path(
                    &strip_windows_verbatim_prefix(&plain_dir).to_string_lossy(),
                    current_platform(),
                )
                .git_path
            );
            assert_eq!(
                fs::read(plain_dir.join("plain_replacement_sentinel.txt"))
                    .expect("plain replacement sentinel must remain untouched"),
                plain_sentinel_bytes
            );
            let captured_plain = plain_frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let _ = assert_clone_stream_invariants(
                &captured_plain,
                &plain_op_id,
                CloneTerminalKind::Cancelled,
            );
            fs::remove_dir_all(&plain_dir).expect("cleanup test plain replacement dir");
        }

        // ------------------------------------------------------------------
        // 场景 5a：成功克隆仅在完成时登记一次（核对 repo_manager 与 recents）+ 迟到帧/终态后追帧拒收
        // ------------------------------------------------------------------
        let ok_target = targets_root.join("cloned-ok-delivery");
        let ok_op_id = "op-b08-ok-delivery".to_string();
        let ok_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let ok_frames_cb = Arc::clone(&ok_frames);
        let open_count_during_progress: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
        let open_count_cb = Arc::clone(&open_count_during_progress);
        let repo_mgr_probe = Arc::clone(&state.repo_manager);

        let open_before_ok = state.repo_manager.list_open_repo_ids().len();
        let recents_before_ok = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks before successful clone")
            .recents
            .len();

        let ok_resp = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: slow.remote_url(),
                target_path: ok_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: ok_op_id.clone(),
            },
            move |frame| {
                if matches!(frame, CloneStreamFrame::Progress { .. }) {
                    open_count_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(repo_mgr_probe.list_open_repo_ids().len());
                }
                ok_frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect("production repo_clone_with_sink_in_state must succeed");

        assert_eq!(ok_resp.operation_id, ok_op_id);
        assert_eq!(ok_resp.terminal_kind, CloneTerminalKind::Completed);
        assert_eq!(ok_resp.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(ok_resp.retained_temp_path.is_none());
        let ok_repo_id = ok_resp
            .repo_id
            .clone()
            .expect("completed clone must return repo_id");
        assert!(ok_resp.worktree_path.is_some());

        // 克隆进行中进度帧期间绝不提前登记到 repo_manager
        let observed_progress_counts = open_count_during_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(
            !observed_progress_counts.is_empty(),
            "successful clone must emit progress frames"
        );
        assert!(
            observed_progress_counts
                .iter()
                .all(|&cnt| cnt == open_before_ok),
            "clone must not register repository before completion: {observed_progress_counts:?}"
        );

        // 完成后恰好登记一次（repo_manager + recents）且 HEAD OID 与远端一致
        let open_after_ok = state.repo_manager.list_open_repo_ids();
        assert_eq!(open_after_ok.len(), open_before_ok + 1);
        let ok_handle = state
            .repo_manager
            .get_handle(&ok_repo_id)
            .expect("completed clone handle must be registered");
        let ok_canon_git = normalize_os_path(
            &strip_windows_verbatim_prefix(ok_handle.git_dir()).to_string_lossy(),
            current_platform(),
        )
        .git_path;
        let recents_after_ok = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks after successful clone")
            .recents;
        assert_eq!(recents_after_ok.len(), recents_before_ok + 1);
        let matched_recent_count = recents_after_ok
            .iter()
            .filter(|r| r.canonical_git_dir_path == ok_canon_git)
            .count();
        assert_eq!(
            matched_recent_count, 1,
            "completed clone must be recorded in recents strictly once"
        );
        assert_eq!(
            run_readonly_git_probe(&ok_target, work_tmp.path(), &["rev-parse", "HEAD"]),
            slow.remote_head_oid()
        );

        // 验证全部流式帧不变量，并验证迟到帧与终态后追帧一律被帧序列校验拒收
        let captured_ok = ok_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut ok_validator =
            assert_clone_stream_invariants(&captured_ok, &ok_op_id, CloneTerminalKind::Completed);
        let next_seq = ok_validator.last_seq() + 1;
        assert_eq!(
            ok_validator.accept(&CloneStreamFrame::Progress {
                operation_id: ok_op_id.clone(),
                seq: next_seq,
                phase: ClonePhase::Receiving,
                percent: Some(50),
                received: Some(50),
                total: Some(100),
                message: Some("late progress after Completed".to_string()),
            }),
            Err("after_terminal")
        );
        assert_eq!(
            ok_validator.accept(&CloneStreamFrame::Progress {
                operation_id: ok_op_id.clone(),
                seq: 1,
                phase: ClonePhase::Preparing,
                percent: None,
                received: None,
                total: None,
                message: Some("stale seq=1 after Completed".to_string()),
            }),
            Err("after_terminal")
        );
        assert_eq!(
            ok_validator.accept(&CloneStreamFrame::Cancelled {
                operation_id: ok_op_id.clone(),
                seq: next_seq,
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            }),
            Err("after_terminal")
        );
        assert_eq!(
            ok_validator.accept(&CloneStreamFrame::Failed {
                operation_id: ok_op_id.clone(),
                seq: next_seq,
                error: AppError::git_error(
                    "late failure after Completed",
                    Some(128),
                    None,
                    Some(ok_op_id.clone()),
                    None,
                    None,
                ),
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            }),
            Err("after_terminal")
        );

        // 完成后取消幂等拒收
        let post_ok_cancel = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: ok_op_id.clone(),
        })
        .await
        .expect("cancel after completion must be idempotent");
        assert!(!post_ok_cancel.accepted);
        assert!(post_ok_cancel.already_terminal);
        assert_eq!(post_ok_cancel.cleanup_status, CloneCleanupStatus::NotNeeded);

        assert!(commands::repo_close_in_state(&state, ok_repo_id)
            .await
            .expect("close completed cloned repo"));

        // ------------------------------------------------------------------
        // 场景 5b：失败克隆不登记（无 repo_manager 句柄、无新增 recents、无目标残留）
        // ------------------------------------------------------------------
        let fail_target = targets_root.join("cloned-failed-remote");
        let missing_remote_path = work_tmp.path().join("does-not-exist-remote.git");
        let missing_remote_url = format!(
            "file:///{}",
            strip_windows_verbatim_prefix(&missing_remote_path)
                .to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches('/')
        );
        let fail_op_id = "op-b08-failed-remote".to_string();
        let fail_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let fail_frames_cb = Arc::clone(&fail_frames);
        let recents_before_fail = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks before failed clone")
            .recents
            .len();

        let fail_resp = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: missing_remote_url,
                target_path: fail_target.to_string_lossy().into_owned(),
                branch: None,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: fail_op_id.clone(),
            },
            move |frame| {
                fail_frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect("failed clone returns structured Failed response");
        assert_eq!(fail_resp.terminal_kind, CloneTerminalKind::Failed);
        assert!(fail_resp.repo_id.is_none());
        assert!(fail_resp.worktree_path.is_none());
        assert!(!fail_target.exists());
        assert!(state.repo_manager.list_open_repo_ids().is_empty());
        assert_eq!(
            commands::bookmarks_list_in_state(&state)
                .await
                .expect("list bookmarks after failed clone")
                .recents
                .len(),
            recents_before_fail
        );
        let captured_fail = fail_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ =
            assert_clone_stream_invariants(&captured_fail, &fail_op_id, CloneTerminalKind::Failed);
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// 验收用例 b09（11D.4 + R2 强化）：
/// - 独立隔离应用数据（零读取真实宿主 `~/.gitconfig`）、独立隔离全局配置与双独立临时仓（repoA、repoB）；
/// - 覆盖继承态读取、单字段局部更新（其余 `Keep`）、全三键更新与 `Clear`/`Inherit` 恢复继承；
/// - 覆盖过期 `configVersion` / 外部变更 `StaleState` 零写入、跨平台只读配置部分失败如实回读与符号链接配置越界拒收（D-R1-P0-01）；
/// - 覆盖未知字段（`userSigningKey`）JSON 反序列化严格拒收；
/// - 覆盖逐请求 Q11 审计（真实 `git` argv 捕获、完整 `--local` 键差集、`--show-scope --show-origin` 来源隔离与含符号链接的文件清单差集）；
/// - 覆盖双仓启签真实提交 + `git verify-commit HEAD` 验签 + 禁签无签名头校验 + 双仓关闭后重开身份持久化回读（D-R1-P1-12/13）。
#[test]
fn b09_repo_identity_local_isolation_inheritance_readonly_and_q11_diff() {
    let app_data_fixture = IsolatedDTrackFixture::new("b09");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let work_guard = ExclusiveTempDir::new_or_panic("turret-11d-b09-work");
    let work_root = work_guard.path();

    // 1. 构造隔离 GPG 测试替身与预设隔离全局配置（签名后端仅放隔离全局配置，本地 .git/config 绝不写非白名单键）
    let gpg_double = IsolatedGpgTestDouble::create("TURRET11DB09KEY");
    let gpg_prog = gpg_double.git_program_path();
    let global_cfg_path = work_root.join("b09-global.gitconfig");
    let global_cfg_content = format!(
        "[user]\n\tname = Global B09 Author\n\temail = global-b09@turret.example\n\tsigningkey = TURRET11DB09KEY\n[commit]\n\tgpgSign = true\n[gpg]\n\tformat = openpgp\n\tprogram = {gpg_prog}\n"
    );
    fs::write(&global_cfg_path, global_cfg_content.as_bytes())
        .expect("write isolated b09 global gitconfig");
    let mut b09_iso_envs = build_isolated_extra_envs(work_root, Some(&global_cfg_path));
    // 固定提交时间戳以确保测试完全确定（刻意不设 GIT_AUTHOR_NAME/EMAIL，验证身份完全来自仓库/全局配置）
    b09_iso_envs.push((
        OsString::from("GIT_AUTHOR_DATE"),
        OsString::from("1720000000 +0000"),
    ));
    b09_iso_envs.push((
        OsString::from("GIT_COMMITTER_DATE"),
        OsString::from("1720000000 +0000"),
    ));
    let system_cfg_path = work_root.join("iso-system.gitconfig");
    let global_cfg_before = fs::read(&global_cfg_path).expect("read global cfg before");
    let system_cfg_before = fs::read(&system_cfg_path).expect("read system cfg before");

    // 2. 初始化两个完全独立且未设置本地身份覆盖的测试仓（repoA、repoB）
    let repo_a_dir = work_root.join("repo-a");
    let repo_b_dir = work_root.join("repo-b");
    init_b09_repo_without_local_identity(&repo_a_dir, work_root, &global_cfg_path);
    init_b09_repo_without_local_identity(&repo_b_dir, work_root, &global_cfg_path);

    let argv_spy = B09GitArgvSpy::create();
    let q11_audit = Q11AuditContext {
        spy: &argv_spy,
        work_root,
        global_cfg_path: &global_cfg_path,
        system_cfg_path: &system_cfg_path,
        app_data_dir: &app_data_dir,
    };

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_env_and_data_dir(argv_spy.env_state(), &app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        state.set_git_env_overrides(b09_iso_envs.clone());

        let snap_a = commands::repo_open_in_state(
            &state,
            repo_a_dir.to_string_lossy().into_owned(),
            Some("win-b09-repo-a"),
            None,
        )
        .await
        .expect("open repoA for b09");
        let snap_b = commands::repo_open_in_state(
            &state,
            repo_b_dir.to_string_lossy().into_owned(),
            Some("win-b09-repo-b"),
            None,
        )
        .await
        .expect("open repoB for b09");

        let repo_a_id = snap_a.repo_id.clone();
        let repo_b_id = snap_b.repo_id.clone();
        assert_ne!(repo_a_id, repo_b_id);

        // D-R2-P1-07：恢复 R1 整段六项 Q11 隔离基线（工作区、.git、另一独立仓、应用数据目录、隔离全局与系统配置）
        let repo_a_worktree_before = capture_dir_sha256_manifest(&repo_a_dir, true);
        let repo_a_git_before = capture_dir_sha256_manifest(&repo_a_dir.join(".git"), false);
        let repo_b_all_before = capture_dir_sha256_manifest(&repo_b_dir, false);
        let app_data_before = capture_dir_sha256_manifest(&app_data_dir, false);

        // ------------------------------------------------------------------
        // 3. 未设置本地覆盖时读取：经逐次 Q11 零改动审计，显示 Global 继承且生效值等于隔离全局配置
        // ------------------------------------------------------------------
        let id_a_initial: RepoIdentitySnapshot = audited_repo_get_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityRequest {
                repo_id: repo_a_id.clone(),
            },
            "step3-get-initial-repo-a",
        )
        .await
        .expect("get initial repoA identity");
        assert_eq!(id_a_initial.repo_id, repo_a_id);
        assert!(!id_a_initial.shares_git_dir);
        assert!(!id_a_initial.config_version.trim().is_empty());
        assert_eq!(id_a_initial.user_name.local_value, None);
        assert_eq!(
            id_a_initial.user_name.effective_value.as_deref(),
            Some("Global B09 Author")
        );
        assert_eq!(id_a_initial.user_name.origin, IdentityValueOrigin::Global);
        assert_eq!(id_a_initial.user_email.local_value, None);
        assert_eq!(
            id_a_initial.user_email.effective_value.as_deref(),
            Some("global-b09@turret.example")
        );
        assert_eq!(id_a_initial.user_email.origin, IdentityValueOrigin::Global);
        assert_eq!(id_a_initial.gpg_sign.local_setting, GpgSignSetting::Inherit);
        assert_eq!(id_a_initial.gpg_sign.effective_enabled, Some(true));
        assert_eq!(id_a_initial.gpg_sign.origin, IdentityValueOrigin::Global);

        // ------------------------------------------------------------------
        // 4. 只改一项（仅改 user.name，其余 Keep）：逐次 Q11 审计 + 仅 user.name 变 Local
        // ------------------------------------------------------------------
        let only_name_resp = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-only-name".to_string(),
                expected_config_version: id_a_initial.config_version.clone(),
                expected_common_git_dir_path: id_a_initial.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "RepoA Only Name".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            "step4-only-name",
            false,
            true,
        )
        .await
        .expect("update only user.name on repoA");
        assert!(only_name_resp.all_succeeded);
        let name_res = only_name_resp
            .results
            .iter()
            .find(|r| r.field == RepoIdentityField::UserName)
            .expect("userName write result");
        assert!(name_res.succeeded);
        assert_eq!(name_res.git_config_key, RepoIdentityGitConfigKey::UserName);
        assert_eq!(name_res.requested_op, RepoIdentityPatchOp::Set);
        assert!(name_res.error.is_none());

        assert_eq!(
            only_name_resp.snapshot.user_name.local_value.as_deref(),
            Some("RepoA Only Name")
        );
        assert_eq!(
            only_name_resp.snapshot.user_name.effective_value.as_deref(),
            Some("RepoA Only Name")
        );
        assert_eq!(
            only_name_resp.snapshot.user_name.origin,
            IdentityValueOrigin::Local
        );
        assert_eq!(only_name_resp.snapshot.user_email.local_value, None);
        assert_eq!(
            only_name_resp.snapshot.user_email.origin,
            IdentityValueOrigin::Global
        );
        assert_eq!(
            only_name_resp.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Inherit
        );
        assert_eq!(
            only_name_resp.snapshot.gpg_sign.origin,
            IdentityValueOrigin::Global
        );
        assert_ne!(
            only_name_resp.snapshot.config_version,
            id_a_initial.config_version
        );
        assert_eq!(
            read_b09_local_config_optional(&repo_a_dir, work_root, &global_cfg_path, "user.name")
                .as_deref(),
            Some("RepoA Only Name")
        );
        assert_eq!(
            read_b09_local_config_optional(&repo_a_dir, work_root, &global_cfg_path, "user.email"),
            None
        );
        assert_eq!(
            read_b09_local_config_optional(
                &repo_a_dir,
                work_root,
                &global_cfg_path,
                "commit.gpgSign"
            ),
            None
        );

        // ------------------------------------------------------------------
        // 5. 分别修改 user.email、commit.gpgSign（Disabled / Enabled / Inherit）与 Clear 恢复继承（逐次 Q11 审计）
        // ------------------------------------------------------------------
        let set_email_and_disable_gpg = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-email-gpg-disabled".to_string(),
                expected_config_version: only_name_resp.snapshot.config_version.clone(),
                expected_common_git_dir_path: only_name_resp.snapshot.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Keep,
                user_email: StringFieldPatch::Set {
                    value: "repoa-custom@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Disabled,
                },
            },
            "step5a-email-and-gpg-disabled",
            false,
            true,
        )
        .await
        .expect("set user.email and disable commit.gpgSign");
        assert!(set_email_and_disable_gpg.all_succeeded);
        assert_eq!(
            set_email_and_disable_gpg
                .snapshot
                .user_email
                .local_value
                .as_deref(),
            Some("repoa-custom@turret.local")
        );
        assert_eq!(
            set_email_and_disable_gpg.snapshot.user_email.origin,
            IdentityValueOrigin::Local
        );
        assert_eq!(
            set_email_and_disable_gpg.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Disabled
        );
        assert_eq!(
            set_email_and_disable_gpg
                .snapshot
                .gpg_sign
                .effective_enabled,
            Some(false)
        );
        assert_eq!(
            set_email_and_disable_gpg.snapshot.gpg_sign.origin,
            IdentityValueOrigin::Local
        );

        let enable_gpg = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-gpg-enabled".to_string(),
                expected_config_version: set_email_and_disable_gpg.snapshot.config_version.clone(),
                expected_common_git_dir_path: set_email_and_disable_gpg
                    .snapshot
                    .common_git_dir_path
                    .clone(),
                user_name: StringFieldPatch::Keep,
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Enabled,
                },
            },
            "step5b-gpg-enabled",
            false,
            true,
        )
        .await
        .expect("set commit.gpgSign Enabled");
        assert!(enable_gpg.all_succeeded);
        assert_eq!(
            enable_gpg.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Enabled
        );
        assert_eq!(enable_gpg.snapshot.gpg_sign.effective_enabled, Some(true));
        assert_eq!(
            enable_gpg.snapshot.gpg_sign.origin,
            IdentityValueOrigin::Local
        );

        let clear_and_inherit = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-clear-and-inherit".to_string(),
                expected_config_version: enable_gpg.snapshot.config_version.clone(),
                expected_common_git_dir_path: enable_gpg.snapshot.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Clear,
                user_email: StringFieldPatch::Clear,
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Inherit,
                },
            },
            "step5c-clear-and-inherit",
            false,
            true,
        )
        .await
        .expect("clear userName/userEmail and inherit gpgSign");
        assert!(clear_and_inherit.all_succeeded);
        assert_eq!(clear_and_inherit.snapshot.user_name.local_value, None);
        assert_eq!(
            clear_and_inherit.snapshot.user_name.origin,
            IdentityValueOrigin::Global
        );
        assert_eq!(
            clear_and_inherit
                .snapshot
                .user_name
                .effective_value
                .as_deref(),
            Some("Global B09 Author")
        );
        assert_eq!(clear_and_inherit.snapshot.user_email.local_value, None);
        assert_eq!(
            clear_and_inherit.snapshot.user_email.origin,
            IdentityValueOrigin::Global
        );
        assert_eq!(
            clear_and_inherit.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Inherit
        );
        assert_eq!(
            clear_and_inherit.snapshot.gpg_sign.origin,
            IdentityValueOrigin::Global
        );
        assert_eq!(
            clear_and_inherit.snapshot.gpg_sign.effective_enabled,
            Some(true)
        );

        let set_gpg_off = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-gpg-off-for-clear".to_string(),
                expected_config_version: clear_and_inherit.snapshot.config_version.clone(),
                expected_common_git_dir_path: clear_and_inherit
                    .snapshot
                    .common_git_dir_path
                    .clone(),
                user_name: StringFieldPatch::Keep,
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Disabled,
                },
            },
            "step5d-gpg-off-for-clear",
            false,
            true,
        )
        .await
        .expect("disable gpgSign before testing Clear");
        assert_eq!(
            set_gpg_off.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Disabled
        );

        let cleared_gpg = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-gpg-clear".to_string(),
                expected_config_version: set_gpg_off.snapshot.config_version.clone(),
                expected_common_git_dir_path: set_gpg_off.snapshot.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Keep,
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Clear,
            },
            "step5e-gpg-clear",
            false,
            true,
        )
        .await
        .expect("clear gpgSign local override");
        assert!(cleared_gpg.all_succeeded);
        assert_eq!(
            cleared_gpg.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Inherit
        );
        assert_eq!(
            cleared_gpg.snapshot.gpg_sign.origin,
            IdentityValueOrigin::Global
        );

        // ------------------------------------------------------------------
        // 6. configVersion 过期（传旧版本 & 外部真实修改）与 commonGitDir 错配 -> StaleState 且逐次零写入
        // ------------------------------------------------------------------
        let repo_a_cfg_file = repo_a_dir.join(".git").join("config");
        let cfg_bytes_before_stale = fs::read(&repo_a_cfg_file).expect("read repoA config");

        let stale_old_ver_err = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-stale-old-ver".to_string(),
                expected_config_version: id_a_initial.config_version.clone(),
                expected_common_git_dir_path: cleared_gpg.snapshot.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Should Not Write Stale".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            "step6a-stale-old-version",
            true,
            false,
        )
        .await
        .expect_err("stale expectedConfigVersion must fail with StaleState");
        assert_eq!(stale_old_ver_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read(&repo_a_cfg_file).expect("read repoA config after stale old ver"),
            cfg_bytes_before_stale
        );

        let stale_gitdir_err = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-stale-gitdir".to_string(),
                expected_config_version: cleared_gpg.snapshot.config_version.clone(),
                expected_common_git_dir_path: repo_b_dir
                    .join(".git")
                    .to_string_lossy()
                    .into_owned(),
                user_name: StringFieldPatch::Set {
                    value: "Should Not Write Wrong GitDir".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            "step6b-stale-gitdir",
            true,
            false,
        )
        .await
        .expect_err("mismatched expectedCommonGitDirPath must fail with StaleState");
        assert_eq!(stale_gitdir_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read(&repo_a_cfg_file).expect("read repoA config after stale gitdir"),
            cfg_bytes_before_stale
        );

        // 外部进程先修改 .git/config，再单独对持旧 configVersion 的身份命令执行逐次 Q11 零写入审计
        let mut ext_cmd = build_isolated_git_cmd(
            &repo_a_dir,
            work_root,
            &["config", "--local", "user.name", "External Drift Author"],
            false,
        );
        for (k, v) in &b09_iso_envs {
            ext_cmd.env(k, v);
        }
        assert!(ext_cmd
            .output()
            .expect("external git config write")
            .status
            .success());
        let cfg_bytes_after_external =
            fs::read(&repo_a_cfg_file).expect("read repoA config after external write");

        let external_stale_err = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-external-drift".to_string(),
                expected_config_version: cleared_gpg.snapshot.config_version.clone(),
                expected_common_git_dir_path: cleared_gpg.snapshot.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Must Not Overwrite External Drift".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            "step6c-external-drift-stale",
            true,
            false,
        )
        .await
        .expect_err("external config drift must reject stale write with StaleState");
        assert_eq!(external_stale_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read(&repo_a_cfg_file).expect("read repoA config after external stale"),
            cfg_bytes_after_external
        );

        // ------------------------------------------------------------------
        // 7. 未知字段（userSigningKey 等）JSON 反序列化严格拒收与白名单校验
        // ------------------------------------------------------------------
        let unknown_top_field_payload = json!({
            "repoId": repo_a_id,
            "operationId": "op-b09-unknown-field",
            "expectedConfigVersion": "cfg-v1",
            "expectedCommonGitDirPath": cleared_gpg.snapshot.common_git_dir_path,
            "userName": { "op": "keep" },
            "userEmail": { "op": "keep" },
            "gpgSign": { "op": "keep" },
            "userSigningKey": "DEADBEEF12345678"
        });
        assert!(
            serde_json::from_value::<RepoIdentityUpdateRequest>(unknown_top_field_payload).is_err(),
            "unknown field userSigningKey must be rejected by serde deny_unknown_fields"
        );
        let unknown_patch_field_payload = json!({
            "repoId": repo_a_id,
            "operationId": "op-b09-unknown-patch",
            "expectedConfigVersion": "cfg-v1",
            "expectedCommonGitDirPath": cleared_gpg.snapshot.common_git_dir_path,
            "userName": { "op": "keep", "unexpected": true },
            "userEmail": { "op": "keep" },
            "gpgSign": { "op": "keep" }
        });
        assert!(
            serde_json::from_value::<RepoIdentityUpdateRequest>(unknown_patch_field_payload)
                .is_err(),
            "unknown field inside Keep patch must be rejected"
        );
        assert!(!is_allowed_repo_identity_git_key("user.signingKey"));
        assert!(!is_allowed_repo_identity_git_key("gpg.format"));
        assert_eq!(
            validate_repo_identity_update_request(&RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-newline".to_string(),
                expected_config_version: "cfg-v1".to_string(),
                expected_common_git_dir_path: cleared_gpg.snapshot.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Bad\nName".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            })
            .expect_err("control characters in user.name must be rejected")
            .code,
            AppErrorCode::InvalidInput
        );

        // ------------------------------------------------------------------
        // 8. 只读本地配置文件场景（跨平台 set_readonly(true) + Drop 恢复 set_readonly(false)）
        // ------------------------------------------------------------------
        let ro_snap_before = audited_repo_get_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityRequest {
                repo_id: repo_a_id.clone(),
            },
            "step8-get-before-readonly",
        )
        .await
        .expect("read repoA snapshot before readonly test");
        let cfg_bytes_before_ro = fs::read(&repo_a_cfg_file).expect("read config before readonly");
        {
            let _ro_guard = ReadonlyPathGuard::protect(vec![repo_a_cfg_file.clone()]);
            let ro_resp = audited_repo_set_identity(
                &q11_audit,
                &state,
                &repo_a_dir,
                &repo_b_dir,
                RepoIdentityUpdateRequest {
                    repo_id: repo_a_id.clone(),
                    operation_id: "op-b09-readonly-fail".to_string(),
                    expected_config_version: ro_snap_before.config_version.clone(),
                    expected_common_git_dir_path: ro_snap_before.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Readonly Attempt Name".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "readonly@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
                "step8-readonly-config",
                true,
                false,
            )
            .await
            .expect("readonly config write failure must return structured response with snapshot");

            assert!(
                !ro_resp.all_succeeded,
                "readonly config write must report all_succeeded=false: {ro_resp:?}"
            );
            assert!(ro_resp
                .results
                .iter()
                .all(|r| is_allowed_repo_identity_git_key(r.git_config_key.as_str())));

            let ro_name_res = ro_resp
                .results
                .iter()
                .find(|r| r.field == RepoIdentityField::UserName)
                .expect("readonly userName result entry");
            let ro_email_res = ro_resp
                .results
                .iter()
                .find(|r| r.field == RepoIdentityField::UserEmail)
                .expect("readonly userEmail result entry");
            let ro_gpg_res = ro_resp
                .results
                .iter()
                .find(|r| r.field == RepoIdentityField::GpgSign)
                .expect("readonly gpgSign result entry");
            assert!(!ro_name_res.succeeded && ro_name_res.error.is_some());
            assert!(!ro_email_res.succeeded && ro_email_res.error.is_some());
            assert!(
                ro_gpg_res.succeeded
                    && ro_gpg_res.requested_op == RepoIdentityPatchOp::Keep
                    && ro_gpg_res.error.is_none()
            );

            assert_eq!(ro_resp.snapshot.user_name, ro_snap_before.user_name);
            assert_eq!(ro_resp.snapshot.user_email, ro_snap_before.user_email);
            assert_eq!(ro_resp.snapshot.gpg_sign, ro_snap_before.gpg_sign);
            assert_eq!(
                fs::read(&repo_a_cfg_file).expect("read config during readonly test"),
                cfg_bytes_before_ro
            );
        }

        // ------------------------------------------------------------------
        // 9（D-R2-P1-07）：恢复 R1 整段六项 Q11 全量文件差集核验
        // （整段身份读写期间仅目标仓 repoA/.git/config 变更，其余工作区、Index、repoB、应用数据目录、全局与系统配置全部零变更）
        // ------------------------------------------------------------------
        let repo_a_worktree_after_id = capture_dir_sha256_manifest(&repo_a_dir, true);
        let repo_a_git_after_id = capture_dir_sha256_manifest(&repo_a_dir.join(".git"), false);
        let repo_b_all_after_id = capture_dir_sha256_manifest(&repo_b_dir, false);
        let app_data_after_id = capture_dir_sha256_manifest(&app_data_dir, false);

        assert!(
            diff_sha256_manifests(&repo_a_worktree_before, &repo_a_worktree_after_id).is_empty(),
            "Q11 whole-span violation: repoA worktree must remain byte-for-byte unchanged during identity operations"
        );
        let repo_a_git_diff = diff_sha256_manifests(&repo_a_git_before, &repo_a_git_after_id);
        let expected_only_config: BTreeSet<String> = ["config".to_string()].into_iter().collect();
        assert_eq!(
            repo_a_git_diff, expected_only_config,
            "Q11 whole-span violation: repoA .git diff must contain strictly 'config', got {repo_a_git_diff:?}"
        );
        assert!(
            diff_sha256_manifests(&repo_b_all_before, &repo_b_all_after_id).is_empty(),
            "Q11 whole-span violation: independent repoB must remain completely untouched"
        );
        assert!(
            diff_sha256_manifests(&app_data_before, &app_data_after_id).is_empty(),
            "Q11 whole-span violation: app_data_dir must have zero writes during identity operations"
        );
        assert_eq!(
            fs::read(&global_cfg_path).expect("read isolated global cfg after whole-span identity ops"),
            global_cfg_before,
            "Q11 whole-span violation: isolated global gitconfig must remain byte-for-byte untouched"
        );
        assert_eq!(
            fs::read(&system_cfg_path).expect("read isolated system cfg after whole-span identity ops"),
            system_cfg_before,
            "Q11 whole-span violation: isolated system gitconfig must remain byte-for-byte untouched"
        );

        // ------------------------------------------------------------------
        // 8b（D-R1-P0-01 / D-R2-P0-01 / D-R2-P1-07）：.git/config 与 .git/config.lock 符号链接指向仓外可写诱饵 ->
        // 必须拒绝写入且外部诱饵与完整六项 Q11 清单 100% 零变化
        // ------------------------------------------------------------------
        {
            let sym_repo_dir = work_root.join("repo-symlink-guard");
            init_b09_repo_without_local_identity(&sym_repo_dir, work_root, &global_cfg_path);
            let sym_cfg_path = sym_repo_dir.join(".git").join("config");
            let orig_sym_cfg_bytes =
                fs::read(&sym_cfg_path).expect("read original sym_repo config");

            let external_decoy_cfg = work_root.join("external-decoy-writable.gitconfig");
            let mut decoy_bytes = orig_sym_cfg_bytes.clone();
            decoy_bytes.extend_from_slice(
                b"\n[user]\n\tname = External Decoy Protected\n\temail = decoy-ext@invalid.local\n",
            );
            fs::write(&external_decoy_cfg, &decoy_bytes)
                .expect("write external decoy writable gitconfig");
            let decoy_before = fs::read(&external_decoy_cfg).expect("read external decoy before");

            let external_decoy_dir = work_root.join("external-decoy-dir");
            fs::create_dir_all(&external_decoy_dir).expect("create external decoy dir");
            let external_decoy_dir_sentinel = external_decoy_dir.join("decoy-sentinel.txt");
            let decoy_dir_sentinel_bytes = b"EXTERNAL_DECOY_DIR_SENTINEL\n";
            fs::write(&external_decoy_dir_sentinel, decoy_dir_sentinel_bytes)
                .expect("write external decoy dir sentinel");

            fs::remove_file(&sym_cfg_path).expect("remove regular config before symlink swap");
            create_file_symlink_strict_for_test(&external_decoy_cfg, &sym_cfg_path);
            {
                let sym_snap_open = commands::repo_open_in_state(
                    &state,
                    sym_repo_dir.to_string_lossy().into_owned(),
                    Some("win-b09-sym-guard"),
                    None,
                )
                .await
                .expect("open symlink-config repo");
                let sym_repo_id = sym_snap_open.repo_id.clone();
                let sym_id_before = audited_repo_get_identity(
                    &q11_audit,
                    &state,
                    &sym_repo_dir,
                    &repo_b_dir,
                    RepoIdentityRequest {
                        repo_id: sym_repo_id.clone(),
                    },
                    "step8b-get-symlink-config-repo",
                )
                .await
                .expect("read identity snapshot on symlink-config repo");

                let spy_offset_before = argv_spy.read_entries().len();
                let sym_wt_manifest_before = capture_dir_sha256_manifest(&sym_repo_dir, true);
                let sym_git_manifest_before =
                    capture_dir_sha256_manifest(&sym_repo_dir.join(".git"), false);
                let repo_a_all_before_sym = capture_dir_sha256_manifest(&repo_a_dir, false);
                let repo_b_all_before_sym = capture_dir_sha256_manifest(&repo_b_dir, false);
                let app_data_before_sym = capture_dir_sha256_manifest(&app_data_dir, false);
                assert!(
                    sym_git_manifest_before
                        .get("config")
                        .is_some_and(|v| v.starts_with("symlink:")),
                    "Q11 symlink manifest must record .git/config as symlink"
                );

                let sym_write_err = commands::repo_set_identity_in_state(
                    &state,
                    RepoIdentityUpdateRequest {
                        repo_id: sym_repo_id.clone(),
                        operation_id: "op-b09-p0-01-symlink-reject".to_string(),
                        expected_config_version: sym_id_before.config_version.clone(),
                        expected_common_git_dir_path: sym_id_before.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Escaped Symlink Write".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                )
                .await
                .expect_err("D-R1-P0-01: writing identity through symlinked .git/config must fail");
                assert_eq!(sym_write_err.code, AppErrorCode::IoError);
                assert_eq!(
                    sym_write_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(|v| v.as_str()),
                    Some("local_config_symlink"),
                    "D-R1-P0-01: symlinked .git/config rejection must report reason=local_config_symlink: {sym_write_err:?}"
                );

                if argv_spy.is_active() {
                    let spy_after = argv_spy.read_entries();
                    for entry in &spy_after[spy_offset_before..] {
                        assert_eq!(
                            entry.inner_create_no_window,
                            current_platform() == PlatformTarget::Windows,
                            "I-R2-P1-13: b09 git spy inner process must enforce CREATE_NO_WINDOW on Windows"
                        );
                        assert!(
                            audit_git_config_argv_and_extract_written_key(
                                &entry.argv,
                                "step8b-symlink-reject"
                            )
                            .is_none(),
                            "D-R1-P0-01: zero git config write calls allowed when .git/config is symlink"
                        );
                    }
                }
                assert_eq!(
                    fs::read(&external_decoy_cfg).expect("read actual file symlink target after reject"),
                    decoy_before,
                    "RES-R1-P1-05 (Ruling 2): external decoy config behind file symlink must remain byte-for-byte untouched"
                );
                assert!(
                    diff_sha256_manifests(
                        &sym_wt_manifest_before,
                        &capture_dir_sha256_manifest(&sym_repo_dir, true),
                    )
                    .is_empty(),
                    "D-R2-P1-07: symlinked repo worktree must remain untouched"
                );
                assert!(
                    diff_sha256_manifests(
                        &sym_git_manifest_before,
                        &capture_dir_sha256_manifest(&sym_repo_dir.join(".git"), false),
                    )
                    .is_empty(),
                    "D-R1-P0-01: symlinked .git dir manifest must remain untouched"
                );
                assert!(
                    diff_sha256_manifests(
                        &repo_a_all_before_sym,
                        &capture_dir_sha256_manifest(&repo_a_dir, false),
                    )
                    .is_empty(),
                    "D-R2-P1-07: repoA must remain untouched during symlink rejection"
                );
                assert!(
                    diff_sha256_manifests(
                        &repo_b_all_before_sym,
                        &capture_dir_sha256_manifest(&repo_b_dir, false),
                    )
                    .is_empty(),
                    "D-R2-P1-07: repoB must remain untouched during symlink rejection"
                );
                assert!(
                    diff_sha256_manifests(
                        &app_data_before_sym,
                        &capture_dir_sha256_manifest(&app_data_dir, false),
                    )
                    .is_empty(),
                    "D-R2-P1-07: app_data_dir must remain untouched during symlink rejection"
                );
                assert_eq!(
                    fs::read(&global_cfg_path).expect("read global cfg after symlink reject"),
                    global_cfg_before
                );
                assert_eq!(
                    fs::read(&system_cfg_path).expect("read system cfg after symlink reject"),
                    system_cfg_before
                );

                // 8c（D-R2-P0-01 + RES-R1-P1-05 裁定二）：分别独立且强制验收 `.git/config.lock` 为文件符号链接与目录重解析点
                fs::remove_file(&sym_cfg_path).expect("remove config file symlink");
                fs::write(&sym_cfg_path, &orig_sym_cfg_bytes)
                    .expect("restore regular config for config.lock symlink test");
                let sym_lock_path = sym_repo_dir.join(".git").join("config.lock");
                create_file_symlink_strict_for_test(&external_decoy_cfg, &sym_lock_path);
                let lock_id_snap = audited_repo_get_identity(
                    &q11_audit,
                    &state,
                    &sym_repo_dir,
                    &repo_b_dir,
                    RepoIdentityRequest {
                        repo_id: sym_repo_id.clone(),
                    },
                    "step8c-get-lock-symlink-repo",
                )
                .await
                .expect("read identity snapshot before config.lock symlink reject");

                let lock_err = audited_repo_set_identity(
                    &q11_audit,
                    &state,
                    &sym_repo_dir,
                    &repo_b_dir,
                    RepoIdentityUpdateRequest {
                        repo_id: sym_repo_id.clone(),
                        operation_id: "op-b09-p0-01-lock-symlink-reject".to_string(),
                        expected_config_version: lock_id_snap.config_version.clone(),
                        expected_common_git_dir_path: lock_id_snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Escaped Lock Symlink Write".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                    "step8c-config-lock-symlink-reject",
                    true,
                    false,
                )
                .await
                .expect_err("D-R2-P0-01: file symlink .git/config.lock must be rejected before write");
                assert_eq!(lock_err.code, AppErrorCode::IoError);
                assert_eq!(
                    lock_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(|v| v.as_str()),
                    Some("local_config_lock_symlink")
                );
                assert_eq!(
                    fs::read(&external_decoy_cfg).expect("read external decoy after lock file symlink reject"),
                    decoy_before
                );
                fs::remove_file(&sym_lock_path).expect("remove config.lock file symlink");

                // 8c-dir：独立强制验收目录重解析点作为 `.git/config.lock`
                create_dir_reparse_strict_for_test(&external_decoy_dir, &sym_lock_path);
                let lock_dir_err = audited_repo_set_identity(
                    &q11_audit,
                    &state,
                    &sym_repo_dir,
                    &repo_b_dir,
                    RepoIdentityUpdateRequest {
                        repo_id: sym_repo_id.clone(),
                        operation_id: "op-b09-p0-01-lock-dir-reparse-reject".to_string(),
                        expected_config_version: lock_id_snap.config_version.clone(),
                        expected_common_git_dir_path: lock_id_snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Escaped Lock Dir Reparse Write".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                    "step8c-config-lock-dir-reparse-reject",
                    true,
                    false,
                )
                .await
                .expect_err("RES-R1-P1-05: directory reparse .git/config.lock must be rejected before write");
                assert_eq!(lock_dir_err.code, AppErrorCode::IoError);
                assert_eq!(
                    lock_dir_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(|v| v.as_str()),
                    Some("local_config_lock_symlink")
                );
                assert_eq!(
                    fs::read(&external_decoy_dir_sentinel)
                        .expect("read external decoy dir sentinel after lock dir reparse reject"),
                    decoy_dir_sentinel_bytes
                );
                let _ = fs::remove_file(&sym_lock_path).or_else(|_| fs::remove_dir(&sym_lock_path));

                // 8d（RES-R1-P1-05 裁定二）：独立显式验收目录符号链接/Windows 目录联接替换 `.git/config`
                let dir_link_snap = audited_repo_get_identity(
                    &q11_audit,
                    &state,
                    &sym_repo_dir,
                    &repo_b_dir,
                    RepoIdentityRequest {
                        repo_id: sym_repo_id.clone(),
                    },
                    "step8d-get-dir-reparse-config",
                )
                .await
                .expect("read identity snapshot before dir-reparse config");
                fs::remove_file(&sym_cfg_path).expect("remove regular config before dir reparse test");
                create_dir_reparse_strict_for_test(&external_decoy_dir, &sym_cfg_path);
                let dir_link_err = commands::repo_set_identity_in_state(
                    &state,
                    RepoIdentityUpdateRequest {
                        repo_id: sym_repo_id.clone(),
                        operation_id: "op-b09-p1-10-dir-reparse-reject".to_string(),
                        expected_config_version: dir_link_snap.config_version.clone(),
                        expected_common_git_dir_path: dir_link_snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Must Not Write Through Dir Reparse".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                )
                .await
                .expect_err("I-R2-P1-10: directory symlink/junction .git/config must be rejected");
                assert_eq!(dir_link_err.code, AppErrorCode::IoError);
                assert_eq!(
                    dir_link_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(|v| v.as_str()),
                    Some("local_config_symlink")
                );
                assert_eq!(
                    fs::read(&external_decoy_dir_sentinel)
                        .expect("dir reparse target sentinel must remain untouched"),
                    decoy_dir_sentinel_bytes
                );
                let _ = fs::remove_file(&sym_cfg_path).or_else(|_| fs::remove_dir(&sym_cfg_path));
                fs::write(&sym_cfg_path, &orig_sym_cfg_bytes)
                    .expect("restore regular config after dir reparse test");

                let _ = commands::repo_close_in_state(&state, sym_repo_id).await;
            }
        }

        // ------------------------------------------------------------------
        // 10（D-R1-P1-12 & P1-13）：双独立仓经 Q11 逐次审计设置不同身份（repoA 启签、repoB 禁签），
        // 执行真实提交、git verify-commit 验签、禁签无签名头校验，以及关闭后重开两仓身份回读
        // ------------------------------------------------------------------
        let cur_a = audited_repo_get_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityRequest {
                repo_id: repo_a_id.clone(),
            },
            "step10-get-repo-a-before-commit",
        )
        .await
        .expect("reload repoA identity before commit test");
        let cur_b = audited_repo_get_identity(
            &q11_audit,
            &state,
            &repo_b_dir,
            &repo_a_dir,
            RepoIdentityRequest {
                repo_id: repo_b_id.clone(),
            },
            "step10-get-repo-b-before-commit",
        )
        .await
        .expect("load repoB identity before commit test");

        let set_a_final = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-b09-final-repo-a".to_string(),
                expected_config_version: cur_a.config_version.clone(),
                expected_common_git_dir_path: cur_a.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Alice RepoA".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "alice-a@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Enabled,
                },
            },
            "step10-final-repo-a-signed",
            false,
            true,
        )
        .await
        .expect("set repoA final signed identity");
        assert!(set_a_final.all_succeeded);
        assert_eq!(
            set_a_final.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Enabled
        );
        assert_eq!(set_a_final.snapshot.gpg_sign.effective_enabled, Some(true));

        let set_b_final = audited_repo_set_identity(
            &q11_audit,
            &state,
            &repo_b_dir,
            &repo_a_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_b_id.clone(),
                operation_id: "op-b09-final-repo-b".to_string(),
                expected_config_version: cur_b.config_version.clone(),
                expected_common_git_dir_path: cur_b.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Bob RepoB".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "bob-b@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Disabled,
                },
            },
            "step10-final-repo-b-unsigned",
            false,
            true,
        )
        .await
        .expect("set repoB final unsigned identity");
        assert!(set_b_final.all_succeeded);
        assert_eq!(
            set_b_final.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Disabled
        );
        assert_eq!(set_b_final.snapshot.gpg_sign.effective_enabled, Some(false));

        // 10a. 在 repoA 执行真实暂存与启签提交 -> 验证作者/邮箱、gpgsig 对象头与 git verify-commit HEAD
        fs::write(repo_a_dir.join("alice_note.txt"), b"signed commit by Alice RepoA\n")
            .expect("write alice_note.txt");
        let snap_a_pre = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("refresh repoA snapshot");
        let snap_a_staged = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: repo_a_id.clone(),
                paths: vec!["alice_note.txt".to_string()],
                operation_id: "op-b09-stage-a".to_string(),
                expected_state_version: snap_a_pre.state_version,
                expected_index_version: snap_a_pre.index_version,
            },
        )
        .await
        .expect("stage alice_note.txt in repoA");
        let _snap_a_committed = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: repo_a_id.clone(),
                subject: "feat(a): signed commit with repoA local identity".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-b09-commit-a".to_string(),
                expected_state_version: snap_a_staged.state_version,
                expected_index_version: snap_a_staged.index_version,
            },
        )
        .await
        .expect("signed commit in repoA with isolated gpg double must succeed");

        let repo_a_raw_commit = run_b09_readonly_git_probe(
            &repo_a_dir,
            work_root,
            &global_cfg_path,
            &["cat-file", "-p", "HEAD"],
        );
        assert!(
            repo_a_raw_commit.contains("gpgsig -----BEGIN PGP SIGNATURE-----")
                && repo_a_raw_commit.contains("KEY=TURRET11DB09KEY"),
            "repoA enabled-signing commit must embed isolated signature header: {repo_a_raw_commit}"
        );
        assert!(
            repo_a_raw_commit.contains("1720000000 +0000"),
            "RES-R1-P2-01: repoA real commit must use deterministic fixed timestamp: {repo_a_raw_commit}"
        );
        let verify_a_out = build_b09_readonly_git_cmd(
            &repo_a_dir,
            work_root,
            &global_cfg_path,
            &["verify-commit", "HEAD"],
        )
        .output()
        .expect("spawn git verify-commit HEAD on repoA");
        assert!(
            verify_a_out.status.success(),
            "git verify-commit HEAD on repoA must succeed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&verify_a_out.stdout),
            String::from_utf8_lossy(&verify_a_out.stderr)
        );
        let gpg_calls_log = gpg_double.read_calls_log();
        assert!(
            gpg_calls_log.contains("TURRET11DB09KEY") && gpg_calls_log.contains("--verify"),
            "isolated gpg double must record both sign and --verify calls for repoA: {gpg_calls_log}"
        );

        // 10b. 在 repoB 执行真实暂存与禁签提交 -> 验证作者/邮箱且对象头绝不含 gpgsig 签名块
        fs::write(repo_b_dir.join("bob_note.txt"), b"unsigned commit by Bob RepoB\n")
            .expect("write bob_note.txt");
        let snap_b_pre = commands::repo_get_snapshot_in_state(&state, repo_b_id.clone())
            .await
            .expect("refresh repoB snapshot");
        let snap_b_staged = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: repo_b_id.clone(),
                paths: vec!["bob_note.txt".to_string()],
                operation_id: "op-b09-stage-b".to_string(),
                expected_state_version: snap_b_pre.state_version,
                expected_index_version: snap_b_pre.index_version,
            },
        )
        .await
        .expect("stage bob_note.txt in repoB");
        let _snap_b_committed = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: repo_b_id.clone(),
                subject: "feat(b): unsigned commit with repoB local identity".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-b09-commit-b".to_string(),
                expected_state_version: snap_b_staged.state_version,
                expected_index_version: snap_b_staged.index_version,
            },
        )
        .await
        .expect("unsigned commit in repoB with isolated local identity");

        let repo_b_raw_commit = run_b09_readonly_git_probe(
            &repo_b_dir,
            work_root,
            &global_cfg_path,
            &["cat-file", "-p", "HEAD"],
        );
        assert!(
            !repo_b_raw_commit.contains("gpgsig ")
                && !repo_b_raw_commit.contains("BEGIN PGP SIGNATURE"),
            "repoB disabled-signing commit must NOT contain any gpgsig header: {repo_b_raw_commit}"
        );
        assert!(
            repo_b_raw_commit.contains("1720000000 +0000"),
            "RES-R1-P2-01: repoB real commit must use deterministic fixed timestamp: {repo_b_raw_commit}"
        );

        // 只读探针核实两仓 git log 与 git config --local 精确匹配各自选择，互不串扰
        assert_eq!(
            run_b09_readonly_git_probe(
                &repo_a_dir,
                work_root,
                &global_cfg_path,
                &["log", "-1", "--format=%an|%ae"]
            ),
            "Alice RepoA|alice-a@turret.local"
        );
        assert_eq!(
            run_b09_readonly_git_probe(
                &repo_b_dir,
                work_root,
                &global_cfg_path,
                &["log", "-1", "--format=%an|%ae"]
            ),
            "Bob RepoB|bob-b@turret.local"
        );
        assert_eq!(
            read_b09_local_config_optional(&repo_a_dir, work_root, &global_cfg_path, "user.name")
                .as_deref(),
            Some("Alice RepoA")
        );
        assert_eq!(
            read_b09_local_config_optional(&repo_a_dir, work_root, &global_cfg_path, "user.email")
                .as_deref(),
            Some("alice-a@turret.local")
        );
        assert_eq!(
            read_b09_local_config_optional(
                &repo_a_dir,
                work_root,
                &global_cfg_path,
                "commit.gpgSign"
            )
            .as_deref(),
            Some("true")
        );
        assert_eq!(
            read_b09_local_config_optional(&repo_b_dir, work_root, &global_cfg_path, "user.name")
                .as_deref(),
            Some("Bob RepoB")
        );
        assert_eq!(
            read_b09_local_config_optional(&repo_b_dir, work_root, &global_cfg_path, "user.email")
                .as_deref(),
            Some("bob-b@turret.local")
        );
        assert_eq!(
            read_b09_local_config_optional(
                &repo_b_dir,
                work_root,
                &global_cfg_path,
                "commit.gpgSign"
            )
            .as_deref(),
            Some("false")
        );

        // 验证两仓工作区绝无客户端私有文件，隔离全局/系统配置依然字节级未动
        assert_eq!(
            collect_worktree_non_git_entries(&repo_a_dir),
            ["README.md".to_string(), "alice_note.txt".to_string()]
                .into_iter()
                .collect()
        );
        assert_eq!(
            collect_worktree_non_git_entries(&repo_b_dir),
            ["README.md".to_string(), "bob_note.txt".to_string()]
                .into_iter()
                .collect()
        );

        // ------------------------------------------------------------------
        // 10c（D-R1-P1-12）：关闭两个仓库后重新打开，验证持久化身份快照完整回读一致
        // ------------------------------------------------------------------
        assert!(commands::repo_close_in_state(&state, repo_a_id)
            .await
            .expect("close repoA before reopen verification"));
        assert!(commands::repo_close_in_state(&state, repo_b_id)
            .await
            .expect("close repoB before reopen verification"));
        assert!(
            state.repo_manager.list_open_repo_ids().is_empty(),
            "all repos must be closed before reopen verification"
        );

        let reopened_a = commands::repo_open_in_state(
            &state,
            repo_a_dir.to_string_lossy().into_owned(),
            Some("win-b09-repo-a-reopen"),
            None,
        )
        .await
        .expect("reopen repoA for identity readback");
        let reopened_b = commands::repo_open_in_state(
            &state,
            repo_b_dir.to_string_lossy().into_owned(),
            Some("win-b09-repo-b-reopen"),
            None,
        )
        .await
        .expect("reopen repoB for identity readback");

        let reopened_id_a = audited_repo_get_identity(
            &q11_audit,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityRequest {
                repo_id: reopened_a.repo_id.clone(),
            },
            "step10c-get-reopened-repo-a",
        )
        .await
        .expect("readback reopened repoA identity");
        assert_eq!(
            reopened_id_a.user_name.local_value.as_deref(),
            Some("Alice RepoA")
        );
        assert_eq!(
            reopened_id_a.user_name.effective_value.as_deref(),
            Some("Alice RepoA")
        );
        assert_eq!(reopened_id_a.user_name.origin, IdentityValueOrigin::Local);
        assert_eq!(
            reopened_id_a.user_email.local_value.as_deref(),
            Some("alice-a@turret.local")
        );
        assert_eq!(reopened_id_a.user_email.origin, IdentityValueOrigin::Local);
        assert_eq!(
            reopened_id_a.gpg_sign.local_setting,
            GpgSignSetting::Enabled
        );
        assert_eq!(reopened_id_a.gpg_sign.effective_enabled, Some(true));
        assert_eq!(reopened_id_a.gpg_sign.origin, IdentityValueOrigin::Local);

        let reopened_id_b = audited_repo_get_identity(
            &q11_audit,
            &state,
            &repo_b_dir,
            &repo_a_dir,
            RepoIdentityRequest {
                repo_id: reopened_b.repo_id.clone(),
            },
            "step10c-get-reopened-repo-b",
        )
        .await
        .expect("readback reopened repoB identity");
        assert_eq!(
            reopened_id_b.user_name.local_value.as_deref(),
            Some("Bob RepoB")
        );
        assert_eq!(
            reopened_id_b.user_name.effective_value.as_deref(),
            Some("Bob RepoB")
        );
        assert_eq!(reopened_id_b.user_name.origin, IdentityValueOrigin::Local);
        assert_eq!(
            reopened_id_b.user_email.local_value.as_deref(),
            Some("bob-b@turret.local")
        );
        assert_eq!(reopened_id_b.user_email.origin, IdentityValueOrigin::Local);
        assert_eq!(
            reopened_id_b.gpg_sign.local_setting,
            GpgSignSetting::Disabled
        );
        assert_eq!(reopened_id_b.gpg_sign.effective_enabled, Some(false));
        assert_eq!(reopened_id_b.gpg_sign.origin, IdentityValueOrigin::Local);

        let _ = commands::repo_close_in_state(&state, reopened_a.repo_id).await;
        let _ = commands::repo_close_in_state(&state, reopened_b.repo_id).await;
    });

    assert_eq!(
        fs::read(&global_cfg_path).expect("read global cfg at end"),
        global_cfg_before
    );
    assert_eq!(
        fs::read(&system_cfg_path).expect("read system cfg at end"),
        system_cfg_before
    );
    app_data_fixture.assert_isolated_unchanged();
}
