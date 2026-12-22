//! 波次 11A 端到端集成测试（R2 隔离与确定性强化版）：
//! 覆盖 11A.1（多仓注册、别名与 linked worktree `.git` 指针去重、两阶段开窗保留位与回滚、窗口聚焦/切仓/关闭释放、异步书签/分组/最近记录持久化）、
//! 11A.2（引用树与 ahead/behind、历史游标分页、独立 `git diff-tree` 真值比对双 Parent 合并与重命名提交详情 + Commit Diff、Amend 基线）、
//! 11A.3（`repo_init`、`repo_clone` 流式进度与目录保护、传输期与 `Delivering` 期双确定性取消测试、Amend 仅改说明提交）
//! 及 `lib.rs` 接线收敛（R1-P0-02 / 11A-P0-06 全隔离应用数据与诱饵 `bookmarks.json` 守卫、P1-01/P1-03/P1-04/P1-05/P1-06/P1-24/P2-01/P2-02/P2-03/P2-07/P2-09）。

mod support;

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use support::m11_fixtures::{CloneSide, DualCloneFixture, SlowTransportFixture};
use turret_lib::env_fix::EnvFixState;
use turret_lib::git::cli_writer::{clone_repo_with_test_hooks, CloneTestHooks};
use turret_lib::ipc::{
    validate_clone_stream_frame, AmendBaselineRequest, AppError, AppErrorCode,
    BookmarkMutationRequest, BookmarkStoreSnapshot, CloneCancelRequest, CloneCleanupStatus,
    ClonePhase, CloneRepoRequest, CloneStreamFrame, CloneTerminalKind, CommitDetailRequest,
    CommitHistoryRequest, CommitRequest, DiffBasis, DiffKind, DiffRequest, FileChangeStatus,
    HeadKind, InitRepoRequest, IpcEventEnvelope, ListRefsRequest, RefKind, StagePathsRequest,
    SyncAuthMode, WindowFocusOutcome, WindowFocusRequest,
};
use turret_lib::platform::{
    build_git_command_spec, build_std_command_os, current_platform, default_git_program,
    is_executable_file, normalize_os_path, strip_inherited_git_env, AuthMode, ExclusiveTempDir,
    OsCommandSpec, PathResolutionMode, PlatformTarget,
};
use turret_lib::{
    build_native_menu_spec, commands, dispatch_ipc_smoke, dispatch_ipc_smoke_in_state,
    dispatch_native_menu_action_to_targets, focus_or_open_repo_in_state,
    focus_or_open_repo_in_state_with_window_creator, handle_window_close_lifecycle,
    register_action_dispatch_listener, release_window_resources,
    unregister_action_dispatch_listener, ActionDispatchEventPayload, ActionTargetWindow, AppState,
    WindowCloseLifecyclePhase, ACTION_DISPATCH_EVENT,
};

/// 构造多线程 Tokio 运行时（项目 Cargo.toml 未启用 tokio `macros` feature，严禁使用 `tokio::select!` / `tokio::join!`）
fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

/// 构造单线程 Tokio 运行时
fn build_current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

/// RAII 动作监听器注销守卫，避免测试失败泄漏全局监听器
struct ActionListenerGuard(u64);

impl Drop for ActionListenerGuard {
    fn drop(&mut self) {
        let _ = unregister_action_dispatch_listener(self.0);
    }
}

/// 纯标准库 SHA-256 十六进制摘要（用于隔离诱饵 `bookmarks.json` 零变动校验，绝不存储或打印完整书签原文）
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

/// 隔离诱饵书签文件只读摘要（仅保留存在性、字节长度与 SHA-256 哈希，断言失败时严禁输出原始书签字节）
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
            drop(bytes);
            DecoyBookmarksDigest {
                exists: true,
                byte_len,
                sha256_hex,
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => DecoyBookmarksDigest {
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

/// 将任意绝对路径规范化以供夹具边界归属校验（允许末端尚未创建）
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

/// R1-P0-02 / 11A-P0-06 全隔离应用数据与诱饵书签夹具（零真实宿主目录访问、零平台 `#[cfg]`）：
/// 在独立临时夹具根内设置互不相交的 `active-app-data` 与 `decoy-app-data/bookmarks.json`，
/// 仅按长度与 SHA-256 哈希校验诱饵文件未被改动，并断言测试 `AppState` 实际数据路径始终严格落在夹具根内。
struct IsolatedAppDataFixture {
    _root_guard: ExclusiveTempDir,
    fixture_root: PathBuf,
    active_data_dir: PathBuf,
    decoy_data_dir: PathBuf,
    decoy_bookmarks_path: PathBuf,
    decoy_digest_before: DecoyBookmarksDigest,
}

impl IsolatedAppDataFixture {
    fn new(label: &str) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-11a-iso-{label}"));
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
                "id": "decoy-folder-1",
                "name": format!("Decoy Folder ({label})"),
                "parentId": null,
                "sortOrder": 0
            }],
            "bookmarks": [{
                "id": "decoy-bookmark-1",
                "name": "Decoy Protected Repo",
                "worktreePath": "/decoy/nonexistent/repo",
                "canonicalGitDirPath": "/decoy/nonexistent/repo/.git",
                "folderId": "decoy-folder-1",
                "sortOrder": 0,
                "addedAtMs": 1_700_000_000_000_u64,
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
            "active and decoy app-data directories must remain strictly disjoint"
        );

        Self {
            _root_guard: root_guard,
            fixture_root,
            active_data_dir,
            decoy_data_dir,
            decoy_bookmarks_path,
            decoy_digest_before,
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
            digest_after.exists, self.decoy_digest_before.exists,
            "isolated decoy bookmarks.json existence changed (before_len={}, after_len={})",
            self.decoy_digest_before.byte_len, digest_after.byte_len
        );
        assert_eq!(
            digest_after.byte_len, self.decoy_digest_before.byte_len,
            "isolated decoy bookmarks.json byte length changed (before={}, after={})",
            self.decoy_digest_before.byte_len, digest_after.byte_len
        );
        assert_eq!(
            digest_after.sha256_hex, self.decoy_digest_before.sha256_hex,
            "isolated decoy bookmarks.json SHA-256 digest changed (before={:?}, after={:?})",
            self.decoy_digest_before.sha256_hex, digest_after.sha256_hex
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
                "active bookmarks.json '{}' escaped isolated fixture root '{}'",
                canon.display(),
                self.fixture_root.display()
            );
        }
    }
}

/// 在独立隔离环境中执行单条本地 Git 命令（零平台 `#[cfg]`，严禁触碰宿主 `~/.gitconfig`）
fn run_isolated_local_git(repo_dir: &Path, isolation_root: &Path, args: &[&str]) -> String {
    let home_dir = isolation_root.join("isolated-home");
    let xdg_dir = isolation_root.join("isolated-xdg");
    let global_cfg = isolation_root.join("isolated-global.gitconfig");
    let system_cfg = isolation_root.join("isolated-system.gitconfig");
    fs::create_dir_all(&home_dir).expect("create isolated home dir");
    fs::create_dir_all(&xdg_dir).expect("create isolated xdg dir");
    if !global_cfg.exists() {
        fs::write(&global_cfg, b"").expect("create isolated global gitconfig");
    }
    if !system_cfg.exists() {
        fs::write(&system_cfg, b"").expect("create isolated system gitconfig");
    }

    let env_state = EnvFixState::new();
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
        args: args.iter().map(OsString::from).collect(),
        cwd: Some(repo_dir.to_path_buf()),
        policy: template_spec.policy,
    };
    let mut cmd = build_std_command_os(&os_spec);
    strip_inherited_git_env(&mut cmd);
    cmd.env("PATH", env_state.merged_path_env())
        .env("HOME", &home_dir)
        .env("USERPROFILE", &home_dir)
        .env("XDG_CONFIG_HOME", &xdg_dir)
        .env("GIT_CONFIG_GLOBAL", &global_cfg)
        .env("GIT_CONFIG_SYSTEM", &system_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");

    let output = cmd
        .output()
        .unwrap_or_else(|err| panic!("failed spawning isolated git {args:?}: {err}"));
    assert!(
        output.status.success(),
        "isolated git {args:?} failed in {}:\nstdout: {}\nstderr: {}",
        repo_dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// 为通过 `repo_init` 新建的测试仓库配置本地身份与空 Hook 目录（避免受宿主机 GPG 或全局配置影响）
fn configure_local_test_identity(repo_dir: &Path, isolation_root: &Path) {
    let hooks_dir = isolation_root.join("empty-hooks");
    fs::create_dir_all(&hooks_dir).expect("create empty hooks dir");
    let hooks_str = hooks_dir.to_string_lossy().into_owned();
    for (key, val) in [
        ("user.name", "Turret Wave11A"),
        ("user.email", "wave11a@turret.local"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
        ("core.hooksPath", hooks_str.as_str()),
    ] {
        run_isolated_local_git(repo_dir, isolation_root, &["config", "--local", key, val]);
    }
}

/// P2-02：独立调用 `git diff-tree -r --no-commit-id --name-status -M [--root] -z` 提取提交变更文件真值集合
/// （键为目标 `repo_path`，值为 `(FileChangeStatus, old_path)`）
fn collect_git_diff_tree_ground_truth(
    dual: &DualCloneFixture,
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

    let out = dual
        .git_command(CloneSide::CloneA, &args)
        .output()
        .expect("spawn git diff-tree ground truth");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let mut expected = BTreeMap::new();
    let mut parts = out.stdout.split(|&b| b == 0).peekable();
    while let Some(status_raw) = parts.next() {
        if status_raw.is_empty() {
            continue;
        }
        let status_code = std::str::from_utf8(status_raw).expect("valid utf8 diff-tree status");
        let first = status_code.as_bytes()[0];
        match first {
            b'A' | b'M' | b'D' | b'T' => {
                let path_bytes = parts
                    .next()
                    .expect("diff-tree single-path entry must include path");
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
                let prev = expected.insert(path.clone(), (mapped, None));
                assert!(
                    prev.is_none(),
                    "duplicate ground-truth path '{path}' in git diff-tree"
                );
            }
            b'R' | b'C' => {
                let old_bytes = parts
                    .next()
                    .expect("diff-tree rename/copy entry must include old path");
                let new_bytes = parts
                    .next()
                    .expect("diff-tree rename/copy entry must include new path");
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
                let prev = expected.insert(new_path.clone(), (mapped, Some(old_path)));
                assert!(
                    prev.is_none(),
                    "duplicate ground-truth rename/copy path '{new_path}' in git diff-tree"
                );
            }
            other => {
                panic!("unexpected git diff-tree status token '{status_code}' (0x{other:02x})")
            }
        }
    }
    expected
}

/// 跨平台解析本机可用的 Python 3 解释器路径（零 `#[cfg]`，供 P2-01 慢速 `upload-pack` 确定性取消测试使用）
fn resolve_python3_for_test(env_state: &EnvFixState) -> PathBuf {
    let candidates: &[&str] = match current_platform() {
        PlatformTarget::Windows => &["python3.exe", "python.exe", "python3", "python"],
        PlatformTarget::MacOs | PlatformTarget::Linux => &["python3", "python"],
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
    panic!("unable to locate python3 executable for deterministic slow clone cancel test");
}

fn sh_single_quote_token(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

/// 跨平台限速 `git upload-pack` 包装脚本（按块延迟转发对象流并在管道/信号终止时回收子进程，供 P2-01 使用）
const DETERMINISTIC_SLOW_UPLOAD_PACK_PY: &str = r#"import json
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

/// 测试 b01（11A.1 + `lib.rs` + P0-06 + P2-07 + P2-09）：
/// - 隔离应用数据目录书签/分组文件夹异步增删改排与跨重启持久化（零仓库目录污染、零宿主 `bookmarks.json` 污染）；
/// - 多仓去重聚焦、别名路径收敛、linked worktree 独立隔离及 linked worktree `.git` 指针文件别名去重（P2-09）；
/// - 窗口销毁调用 `release_window_resources` 原子摘除并停止具体代次 watcher 与释放句柄；
/// - 非法路径打开失败不产生残留绑定或假书签。
#[test]
fn wave_11a_b01_bookmarks_persistence_and_multi_repo_window_focus_lifecycle() {
    let app_data_fixture = IsolatedAppDataFixture::new("b01");
    let dual = DualCloneFixture::new("11a-b01");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();

    // 构造隶属于 clone_a 的真实 linked worktree，验证与主仓按各自 canonical_git_dir 独立管理
    let linked_wt_dir = dual.work_root().join("clone-a-linked-wt");
    let linked_wt_str = linked_wt_dir.to_string_lossy().into_owned();
    let wt_out = dual
        .git_command(
            CloneSide::CloneA,
            &[
                "worktree",
                "add",
                "-b",
                "feat/11a-linked-wt",
                &linked_wt_str,
            ],
        )
        .output()
        .expect("spawn git worktree add");
    assert!(
        wt_out.status.success(),
        "git worktree add failed: {}",
        String::from_utf8_lossy(&wt_out.stderr)
    );
    assert!(
        linked_wt_dir.join(".git").is_file(),
        "linked worktree must use a .git pointer file"
    );

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // 1. 书签与文件夹异步非阻塞变更（P2-07）+ 模拟进程重启后使用新 AppState::with_data_dir 验证持久化恢复
        let initial_store = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list empty bookmarks async");
        assert!(initial_store.schema_version >= 1);
        assert!(initial_store.folders.is_empty());
        assert!(initial_store.bookmarks.is_empty());

        let after_folder = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::CreateFolder {
                name: "Core Repos".to_string(),
                parent_id: None,
            },
        )
        .await
        .expect("create bookmark folder async");
        assert_eq!(after_folder.folders.len(), 1);
        let folder_id = after_folder.folders[0].id.clone();

        let after_add_a = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::AddBookmark {
                name: "Alpha Repo".to_string(),
                worktree_path: dual.clone_a_path().to_string_lossy().into_owned(),
                folder_id: Some(folder_id.clone()),
            },
        )
        .await
        .expect("add bookmark for clone_a");
        let after_add_b = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::AddBookmark {
                name: "Beta Repo".to_string(),
                worktree_path: dual.clone_b_path().to_string_lossy().into_owned(),
                folder_id: None,
            },
        )
        .await
        .expect("add bookmark for clone_b");
        assert_eq!(after_add_a.bookmarks.len(), 1);
        assert_eq!(after_add_b.bookmarks.len(), 2);

        let bm_a_id = after_add_b
            .bookmarks
            .iter()
            .find(|b| b.name == "Alpha Repo")
            .map(|b| b.id.clone())
            .expect("find Alpha bookmark");
        let bm_b_id = after_add_b
            .bookmarks
            .iter()
            .find(|b| b.name == "Beta Repo")
            .map(|b| b.id.clone())
            .expect("find Beta bookmark");

        let _ = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::RenameFolder {
                folder_id: folder_id.clone(),
                name: "Workspace Repos".to_string(),
            },
        )
        .await
        .expect("rename folder");
        let _ = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::UpdateBookmark {
                bookmark_id: bm_a_id.clone(),
                name: "Alpha Primary".to_string(),
                folder_id: Some(folder_id.clone()),
            },
        )
        .await
        .expect("update Alpha bookmark");
        let _ = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::Reorder {
                folder_ids: vec![folder_id.clone()],
                bookmark_ids: vec![bm_b_id.clone(), bm_a_id.clone()],
            },
        )
        .await
        .expect("reorder bookmarks");

        // 使用独立新建的 AppState::with_data_dir 模拟重启恢复，校验磁盘持久化一致
        let restarted_state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&restarted_state);
        let reloaded = commands::bookmarks_list_in_state(&restarted_state)
            .await
            .expect("reload bookmarks after restart");
        assert_eq!(reloaded.folders.len(), 1);
        assert_eq!(reloaded.folders[0].name, "Workspace Repos");
        assert_eq!(reloaded.bookmarks.len(), 2);
        let reloaded_alpha = reloaded
            .bookmarks
            .iter()
            .find(|b| b.id == bm_a_id)
            .expect("reloaded Alpha bookmark");
        assert_eq!(reloaded_alpha.name, "Alpha Primary");
        assert_eq!(
            reloaded_alpha.folder_id.as_deref(),
            Some(folder_id.as_str())
        );

        // 2. 通过 dispatch_ipc_smoke_in_state 验证 bookmarks_list 线格式往返
        let smoke_list_val = dispatch_ipc_smoke_in_state(
            &state,
            "bookmarks_list",
            json!({}),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("dispatch_ipc_smoke_in_state bookmarks_list");
        let smoke_store: BookmarkStoreSnapshot =
            serde_json::from_value(smoke_list_val).expect("decode BookmarkStoreSnapshot");
        assert_eq!(smoke_store.bookmarks.len(), 2);

        // 3. 多仓开窗、别名去重聚焦与 linked worktree 独立隔离 + `.git` 指针文件别名去重（P2-09）
        let open_a = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: dual.clone_a_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-b01-alpha".to_string()),
                request_id: "req-b01-open-a".to_string(),
            },
            None,
        )
        .await
        .expect("focus_or_open clone_a");
        assert_eq!(open_a.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(open_a.window_label, "win-b01-alpha");
        assert!(open_a.snapshot.is_some());
        let watcher_a = state
            .watcher_registry
            .get_watcher(&open_a.repo_id)
            .expect("watcher registered for clone_a");
        assert!(watcher_a.is_running());
        assert_eq!(
            state
                .repo_manager
                .window_label_for_repo(&open_a.repo_id)
                .as_deref(),
            Some("win-b01-alpha")
        );

        // 同仓路径别名（.git 目录与父级折叠别名）必须聚焦同一已有窗口，绝不新建第二窗口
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
                    request_id: format!("req-b01-alias-{idx}"),
                },
                None,
            )
            .await
            .expect("alias focus must succeed");
            assert_eq!(focused.outcome, WindowFocusOutcome::FocusedExisting);
            assert_eq!(focused.window_label, open_a.window_label);
            assert_eq!(focused.repo_id, open_a.repo_id);
        }

        // 独立仓库 clone_b 与 linked worktree 各自获得独立 repo_id 与独立窗口
        let open_b = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: dual.clone_b_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-b01-beta".to_string()),
                request_id: "req-b01-open-b".to_string(),
            },
            None,
        )
        .await
        .expect("focus_or_open clone_b");
        assert_eq!(open_b.outcome, WindowFocusOutcome::OpenedNew);
        assert_ne!(open_b.repo_id, open_a.repo_id);
        assert_ne!(open_b.window_label, open_a.window_label);

        let open_wt = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: linked_wt_dir.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-b01-linked-wt".to_string()),
                request_id: "req-b01-open-wt".to_string(),
            },
            None,
        )
        .await
        .expect("focus_or_open linked worktree");
        assert_eq!(open_wt.outcome, WindowFocusOutcome::OpenedNew);
        assert_ne!(open_wt.repo_id, open_a.repo_id);
        assert_ne!(open_wt.repo_id, open_b.repo_id);
        assert_ne!(open_wt.window_label, open_a.window_label);

        // P2-09：打开 linked worktree 内的 `.git` 指针文件必须去重收敛并聚焦 linked worktree 已有窗口（绝不新开窗口，也不误映射到主仓）
        let linked_git_pointer = linked_wt_dir.join(".git");
        let focused_wt_pointer = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: linked_git_pointer.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-b01-linked-wt-dup".to_string()),
                request_id: "req-b01-linked-wt-git-pointer".to_string(),
            },
            None,
        )
        .await
        .expect("linked worktree .git pointer file must focus existing linked worktree window");
        assert_eq!(
            focused_wt_pointer.outcome,
            WindowFocusOutcome::FocusedExisting
        );
        assert_eq!(focused_wt_pointer.repo_id, open_wt.repo_id);
        assert_eq!(focused_wt_pointer.window_label, open_wt.window_label);
        assert_eq!(
            focused_wt_pointer.canonical_worktree_path,
            open_wt.canonical_worktree_path
        );
        assert_eq!(
            focused_wt_pointer.canonical_git_dir_path,
            open_wt.canonical_git_dir_path
        );
        assert_ne!(focused_wt_pointer.repo_id, open_a.repo_id);

        // 验证最近打开记录已被写入隔离持久化存储
        let after_recents = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks with recents");
        assert!(
            !after_recents.recents.is_empty(),
            "opening repositories must record recent entries"
        );

        // 4. 打开不存在目录必须失败且绝不残留打开句柄或窗口绑定
        let open_count_before_fail = state.repo_manager.list_open_repo_ids().len();
        let failed_open = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: dual
                    .work_root()
                    .join("nonexistent-dir-b01")
                    .to_string_lossy()
                    .into_owned(),
                preferred_window_label: Some("win-b01-fail".to_string()),
                request_id: "req-b01-fail".to_string(),
            },
            None,
        )
        .await
        .expect_err("opening nonexistent repository must fail");
        assert_eq!(failed_open.code, AppErrorCode::InvalidInput);
        assert_eq!(
            state.repo_manager.list_open_repo_ids().len(),
            open_count_before_fail
        );

        // 5. 关闭 win-b01-alpha 窗口：释放 watcher 与仓库资源，且不影响 clone_b 与 linked_wt
        let closed_a = release_window_resources(&state, &open_a.window_label).await;
        assert_eq!(closed_a.as_deref(), Some(open_a.repo_id.as_str()));
        assert!(!watcher_a.is_running());
        assert!(state
            .watcher_registry
            .get_watcher(&open_a.repo_id)
            .is_none());
        assert!(state.repo_manager.get_handle(&open_a.repo_id).is_err());
        assert!(state
            .repo_manager
            .window_label_for_repo(&open_a.repo_id)
            .is_none());

        // 重复关闭同一窗口幂等返回 None，且其余仓库仍存活
        assert_eq!(
            release_window_resources(&state, &open_a.window_label).await,
            None
        );
        assert!(state.repo_manager.get_handle(&open_b.repo_id).is_ok());
        assert!(state.repo_manager.get_handle(&open_wt.repo_id).is_ok());

        // 释放其余窗口并验证删除书签/文件夹的持久化
        let _ = release_window_resources(&state, &open_b.window_label).await;
        let _ = release_window_resources(&state, &open_wt.window_label).await;
        assert!(state.repo_manager.list_open_repo_ids().is_empty());

        let _ = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::RemoveBookmark {
                bookmark_id: bm_a_id,
            },
        )
        .await
        .expect("remove Alpha bookmark");
        let _ = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::RemoveFolder { folder_id },
        )
        .await
        .expect("remove folder");
        let reloaded_final_state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&reloaded_final_state);
        let reloaded_final = commands::bookmarks_list_in_state(&reloaded_final_state)
            .await
            .expect("reload after deletions");
        assert!(reloaded_final.folders.is_empty());
        assert_eq!(reloaded_final.bookmarks.len(), 1);
        assert_eq!(reloaded_final.bookmarks[0].id, bm_b_id);
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// 测试 b02（11A.2 `repo_list_refs` + R1-P0-02）：
/// 校验多层分支名、远端分支、轻量/附注标签、ahead/behind 分叉计数、工作区脏状态与纯只读零 HEAD 变更。
#[test]
fn wave_11a_b02_refs_tree_ahead_behind_tags_and_dirty_state() {
    let app_data_fixture = IsolatedAppDataFixture::new("b02");
    let dual = DualCloneFixture::new("11a-b02");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();

    // 构造多层本地分支名与轻量/附注标签
    for args in [
        &["branch", "feat/ui/sidebar"][..],
        &["tag", "v0.1.0-light"][..],
        &["tag", "-a", "v0.1.0-ann", "-m", "annotated release tag"][..],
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

    // 构造 main 相对 origin/main 精确领先 2、落后 1 的分叉状态，并制造未提交脏文件
    let ab = dual.setup_ahead_behind(2, 1);
    assert_eq!((ab.ahead, ab.behind), (2, 1));
    fs::write(
        dual.clone_a_path().join("dirty_untracked.txt"),
        b"dirty worktree marker\n",
    )
    .expect("write dirty file");
    let head_before = dual.head_oid(CloneSide::CloneA);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-b02"),
            None,
        )
        .await
        .expect("repo_open_in_state clone_a");

        let refs = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: snap.repo_id.clone(),
            },
        )
        .await
        .expect("repo_list_refs_in_state must succeed");

        assert_eq!(refs.repo_id, snap.repo_id);
        assert!(refs.dirty, "dirty worktree must report dirty=true");
        assert_eq!(refs.head_oid.as_deref(), Some(head_before.as_str()));

        let main_ref = refs
            .local_branches
            .iter()
            .find(|r| r.short_name == "main")
            .expect("local main branch must exist");
        assert!(main_ref.is_head);
        assert_eq!(main_ref.kind, RefKind::LocalBranch);
        assert_eq!(
            main_ref.upstream_full_name.as_deref(),
            Some("refs/remotes/origin/main")
        );
        let main_ab = main_ref
            .ahead_behind
            .expect("tracked main branch must report ahead_behind");
        assert_eq!(main_ab.ahead, 2);
        assert_eq!(main_ab.behind, 1);
        assert!(main_ab.diverged);

        assert!(
            refs.local_branches
                .iter()
                .any(|r| r.short_name == "feat/ui/sidebar"
                    && r.full_name == "refs/heads/feat/ui/sidebar"),
            "nested branch feat/ui/sidebar must be listed"
        );
        assert!(
            refs.remote_branches.iter().any(|r| {
                r.kind == RefKind::RemoteBranch
                    && r.remote_name.as_deref() == Some("origin")
                    && r.full_name == "refs/remotes/origin/main"
            }),
            "remote branch origin/main must be listed"
        );
        assert!(
            refs.tags
                .iter()
                .any(|t| t.kind == RefKind::Tag && t.short_name == "v0.1.0-light"),
            "lightweight tag must be listed"
        );
        assert!(
            refs.tags
                .iter()
                .any(|t| t.kind == RefKind::Tag && t.short_name == "v0.1.0-ann"),
            "annotated tag must be listed"
        );

        // 同时验证 dispatch_ipc_smoke_in_state 路径线格式 JSON 往返
        let smoke_refs = dispatch_ipc_smoke_in_state(
            &state,
            "repo_list_refs",
            json!({ "request": { "repoId": snap.repo_id } }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("dispatch_ipc_smoke_in_state repo_list_refs");
        assert_eq!(smoke_refs["repoId"], json!(snap.repo_id));
        assert_eq!(smoke_refs["dirty"], json!(true));

        // 确认只读列出引用绝不改动 HEAD
        assert_eq!(dual.head_oid(CloneSide::CloneA), head_before);
        assert!(commands::repo_close_in_state(&state, snap.repo_id)
            .await
            .expect("close clone_a"));
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// 测试 b03（11A.2 `repo_list_history` + `repo_get_commit_detail` + P2-02 + P2-03）：
/// 校验同时间戳提交稳定分页无重复无遗漏、按非当前 ref 浏览历史不切换 HEAD、
/// 独立 `git diff-tree` 真值精确比对合并提交 Parent 1 / Parent 2、重命名提交与根提交的完整文件集/状态/新旧路径，
/// 并逐项调用 `DiffBasis::Commit` Diff 验证与 smoke 往返。
#[test]
fn wave_11a_b03_history_pagination_same_timestamp_merge_parents_and_commit_detail() {
    let app_data_fixture = IsolatedAppDataFixture::new("b03");
    let dual = DualCloneFixture::new("11a-b03");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let root_oid = dual.head_oid(CloneSide::CloneA);

    // 连续创建 3 个完全相同时间戳的提交，验证游标翻页不丢不重
    let same_ts = 1_726_000_000_i64;
    let ts_oids = [
        dual.commit_with_timestamp(
            CloneSide::CloneA,
            "same_ts_1.txt",
            b"one\nidentical content for rename tracking\n",
            "chore: same timestamp commit 1",
            same_ts,
        ),
        dual.commit_with_timestamp(
            CloneSide::CloneA,
            "same_ts_2.txt",
            b"two\n",
            "chore: same timestamp commit 2",
            same_ts,
        ),
        dual.commit_with_timestamp(
            CloneSide::CloneA,
            "same_ts_3.txt",
            b"three\n",
            "chore: same timestamp commit 3",
            same_ts,
        ),
    ];

    // 构造真实重命名提交以覆盖 `Renamed` 状态与 `old_path`/`repo_path` 精确真值比对
    let mv_out = dual
        .git_command(
            CloneSide::CloneA,
            &["mv", "same_ts_1.txt", "same_ts_1_renamed.txt"],
        )
        .output()
        .expect("git mv for rename commit");
    assert!(
        mv_out.status.success(),
        "git mv failed: {}",
        String::from_utf8_lossy(&mv_out.stderr)
    );
    let rename_commit_out = dual
        .git_command(
            CloneSide::CloneA,
            &["commit", "-m", "refactor: rename same_ts_1"],
        )
        .output()
        .expect("git commit rename");
    assert!(
        rename_commit_out.status.success(),
        "git commit rename failed: {}",
        String::from_utf8_lossy(&rename_commit_out.stderr)
    );
    let rename_oid = dual.head_oid(CloneSide::CloneA);
    let rename_parent_oid = ts_oids[2].clone();

    // 构造真实双 Parent 合并提交（branch 侧新增 branch_only.txt，main 侧新增 main_only.txt）
    let (merge_oid, merge_parents) = dual.create_merge_commit_in_a(
        "feat/11a-history-merge",
        "branch_only.txt",
        b"from feature side\n",
        "main_only.txt",
        b"from main side\n",
        "merge: integrate feat/11a-history-merge",
    );
    assert_eq!(merge_parents.len(), 2);

    let count_out = dual
        .git_command(CloneSide::CloneA, &["rev-list", "--count", "HEAD"])
        .output()
        .expect("git rev-list --count HEAD");
    assert!(count_out.status.success());
    let expected_total: usize = String::from_utf8_lossy(&count_out.stdout)
        .trim()
        .parse()
        .expect("parse rev-list count");

    // 独立 `git diff-tree` 提取真值文件映射（完整路径集合、状态与新旧路径）
    let truth_p1 = collect_git_diff_tree_ground_truth(&dual, &merge_oid, Some(&merge_parents[0]));
    let truth_p2 = collect_git_diff_tree_ground_truth(&dual, &merge_oid, Some(&merge_parents[1]));
    let truth_root = collect_git_diff_tree_ground_truth(&dual, &root_oid, None);
    let truth_rename =
        collect_git_diff_tree_ground_truth(&dual, &rename_oid, Some(&rename_parent_oid));
    assert_ne!(
        truth_p1, truth_p2,
        "merge commit diff-tree vs Parent 1 and Parent 2 must differ"
    );
    assert_eq!(
        truth_rename.get("same_ts_1_renamed.txt"),
        Some(&(FileChangeStatus::Renamed, Some("same_ts_1.txt".to_string())))
    );

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-b03"),
            None,
        )
        .await
        .expect("repo_open_in_state clone_a");

        // 1. 按 limit=2 分页遍历全部历史
        let mut cursor = None;
        let mut all_entries = Vec::new();
        let mut seen_oids = HashSet::new();
        let mut page_idx = 0usize;
        loop {
            page_idx += 1;
            assert!(page_idx <= 32, "pagination exceeded safe loop bound");
            let page = commands::repo_list_history_in_state(
                &state,
                CommitHistoryRequest {
                    repo_id: snap.repo_id.clone(),
                    ref_name: Some("refs/heads/main".to_string()),
                    cursor: cursor.clone(),
                    limit: 2,
                    request_id: format!("req-b03-page-{page_idx}"),
                },
            )
            .await
            .expect("repo_list_history_in_state page must succeed");

            assert_eq!(page.repo_id, snap.repo_id);
            for entry in &page.entries {
                assert!(
                    seen_oids.insert(entry.oid.clone()),
                    "duplicate commit oid '{}' detected across history pages",
                    entry.oid
                );
            }
            all_entries.extend(page.entries);

            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
            assert!(
                cursor.is_some(),
                "has_more=true page must return a non-empty next_cursor"
            );
        }

        assert_eq!(
            all_entries.len(),
            expected_total,
            "paginated history count must match git rev-list --count HEAD"
        );
        assert!(all_entries[0].is_head);
        assert_eq!(all_entries[0].oid, merge_oid);
        assert!(all_entries[0].is_merge);
        assert_eq!(all_entries[0].parent_oids, merge_parents);

        for ts_oid in &ts_oids {
            assert!(
                seen_oids.contains(ts_oid),
                "same-timestamp commit '{ts_oid}' must not be dropped during pagination"
            );
        }
        let root_entry = all_entries
            .iter()
            .find(|e| e.oid == root_oid)
            .expect("root commit must appear in history");
        assert!(root_entry.is_root);
        assert!(root_entry.parent_oids.is_empty());

        // 2. 按非当前分支 ref 浏览历史，校验 HEAD 纹丝不动
        let branch_page = commands::repo_list_history_in_state(
            &state,
            CommitHistoryRequest {
                repo_id: snap.repo_id.clone(),
                ref_name: Some("refs/heads/feat/11a-history-merge".to_string()),
                cursor: None,
                limit: 10,
                request_id: "req-b03-branch-browse".to_string(),
            },
        )
        .await
        .expect("browse non-HEAD branch history");
        assert!(!branch_page.entries.is_empty());
        assert_eq!(
            branch_page.entries[0].oid, merge_parents[1],
            "feature branch tip must match second parent of merge commit"
        );
        assert_eq!(dual.head_oid(CloneSide::CloneA), merge_oid);

        // 3. P2-02：精确比对 Parent 1、Parent 2、重命名提交与根提交详情与 `git diff-tree` 真值，并逐项校验 Commit Diff
        type ParentDiffCase<'a> = (
            &'a str,
            &'a str,
            Option<&'a str>,
            &'a BTreeMap<String, (FileChangeStatus, Option<String>)>,
        );
        let cases: [ParentDiffCase<'_>; 4] = [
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
                    repo_id: snap.repo_id.clone(),
                    commit_oid: target_oid.to_string(),
                    parent_oid: selected_parent.map(ToString::to_string),
                    request_id: format!("req-b03-detail-{label}"),
                },
            )
            .await
            .unwrap_or_else(|err| panic!("commit detail '{label}' must succeed: {err}"));

            assert_eq!(detail.commit_oid, target_oid);
            assert_eq!(detail.selected_parent_oid.as_deref(), selected_parent);
            if label.starts_with("merge-") {
                assert_eq!(detail.parent_oids, merge_parents);
                assert_eq!(detail.parents.len(), 2);
            } else if label == "root" {
                assert!(detail.parent_oids.is_empty());
            }

            // 完整文件集、状态与新旧路径精确等于独立 git diff-tree 真值（绝不仅用 .any()）
            let mut actual_map: BTreeMap<String, (FileChangeStatus, Option<String>)> =
                BTreeMap::new();
            for entry in &detail.files {
                let dup = actual_map.insert(
                    entry.repo_path.clone(),
                    (entry.status, entry.old_path.clone()),
                );
                assert!(
                    dup.is_none(),
                    "duplicate file '{}' in commit detail '{label}'",
                    entry.repo_path
                );
            }
            assert_eq!(
                actual_map, *expected_truth,
                "commit detail '{label}' files/status/paths must exactly match git diff-tree truth"
            );
            assert!(
                !detail.files.is_empty(),
                "commit detail '{label}' expected non-empty file list"
            );

            // 逐文件调用 Commit 基准 repo_get_diff_in_state，验证每项文件均能生成一致的提交差异
            for (file_idx, file_entry) in detail.files.iter().enumerate() {
                let diff = commands::repo_get_diff_in_state(
                    &state,
                    DiffRequest {
                        repo_id: snap.repo_id.clone(),
                        repo_path: file_entry.repo_path.clone(),
                        basis: DiffBasis::Commit,
                        ignore_whitespace: false,
                        state_version: snap.state_version,
                        index_version: snap.index_version,
                        request_id: Some(format!("req-b03-diff-{label}-{file_idx}")),
                        hunk_index: None,
                        chunk_index: None,
                        commit_oid: Some(target_oid.to_string()),
                        parent_oid: detail.selected_parent_oid.clone(),
                    },
                )
                .await
                .unwrap_or_else(|err| {
                    panic!(
                        "Commit diff for '{label}' file '{}' must succeed: {err}",
                        file_entry.repo_path
                    )
                });
                assert_eq!(diff.repo_id, snap.repo_id);
                assert_eq!(diff.repo_path, file_entry.repo_path);
                assert_eq!(diff.basis, DiffBasis::Commit);
                assert_eq!(diff.commit_oid.as_deref(), Some(target_oid));
                assert_eq!(diff.parent_oid, detail.selected_parent_oid);
                if file_entry.status == FileChangeStatus::Renamed {
                    assert_eq!(diff.old_path, file_entry.old_path);
                    assert_eq!(
                        diff.new_path.as_deref(),
                        Some(file_entry.repo_path.as_str())
                    );
                } else {
                    assert_eq!(diff.kind, DiffKind::Text);
                    assert!(
                        !diff.lines.is_empty(),
                        "text commit diff for '{label}' file '{}' must return diff lines",
                        file_entry.repo_path
                    );
                }
            }
        }

        // 4. P2-03：dispatch_ipc_smoke_in_state 校验非法分页 limit=0 拒收与合法详情真回传
        let bad_limit_err = dispatch_ipc_smoke_in_state(
            &state,
            "repo_list_history",
            json!({
                "request": {
                    "repoId": snap.repo_id,
                    "refName": null,
                    "cursor": null,
                    "limit": 0,
                    "requestId": "req-b03-bad-limit"
                }
            }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect_err("limit=0 must fail with InvalidInput");
        assert_eq!(bad_limit_err.code, AppErrorCode::InvalidInput);

        let smoke_detail = dispatch_ipc_smoke_in_state(
            &state,
            "repo_get_commit_detail",
            json!({
                "request": {
                    "repoId": snap.repo_id,
                    "commitOid": merge_oid,
                    "parentOid": merge_parents[0],
                    "requestId": "req-b03-smoke-detail"
                }
            }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("dispatch_ipc_smoke_in_state repo_get_commit_detail must succeed");
        assert_eq!(smoke_detail["commitOid"], json!(merge_oid));
        assert_eq!(smoke_detail["selectedParentOid"], json!(merge_parents[0]));
        let smoke_files = smoke_detail["files"]
            .as_array()
            .expect("smoke detail files array");
        assert_eq!(smoke_files.len(), truth_p1.len());

        assert!(commands::repo_close_in_state(&state, snap.repo_id)
            .await
            .expect("close clone_a"));
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// 测试 b04（11A.2 `repo_get_amend_baseline` + 11A.3 `repo_commit(amend: true)` + R1-P0-02）：
/// 校验根提交、已推送上游提交、未推送本地提交与合并提交的 Amend 基线标记与仅改说明 Amend 闭环。
#[test]
fn wave_11a_b04_amend_baseline_root_pushed_merge_and_message_only_amend() {
    let app_data_fixture = IsolatedAppDataFixture::new("b04");
    let tmp = ExclusiveTempDir::new_or_panic("turret-11a-b04-root");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let root_repo_dir = tmp.path().join("root-amend-repo");
    let dual = DualCloneFixture::new("11a-b04-dual");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // 1. 根提交仓：通过 repo_init_in_state -> 首提 -> repo_get_amend_baseline_in_state -> 仅改说明 Amend
        let init_resp = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: root_repo_dir.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-b04-init".to_string(),
            },
        )
        .await
        .expect("repo_init_in_state for b04");
        configure_local_test_identity(&root_repo_dir, tmp.path());

        fs::write(root_repo_dir.join("seed.txt"), b"root payload\n").expect("write seed.txt");
        let after_write = commands::repo_get_snapshot_in_state(&state, init_resp.repo_id.clone())
            .await
            .expect("refresh after seed write");
        let staged = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: init_resp.repo_id.clone(),
                paths: vec!["seed.txt".to_string()],
                operation_id: "op-b04-stage".to_string(),
                expected_state_version: after_write.state_version,
                expected_index_version: after_write.index_version,
            },
        )
        .await
        .expect("stage seed.txt");
        let first_commit = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: init_resp.repo_id.clone(),
                subject: "feat: initial root commit".to_string(),
                body: "Original root body.".to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-b04-first-commit".to_string(),
                expected_state_version: staged.state_version,
                expected_index_version: staged.index_version,
            },
        )
        .await
        .expect("create root commit");

        let root_baseline = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: init_resp.repo_id.clone(),
            },
        )
        .await
        .expect("get root amend baseline");
        assert!(root_baseline.is_root_commit);
        assert!(!root_baseline.is_merge_commit);
        assert!(!root_baseline.is_pushed_to_upstream);
        assert!(root_baseline.parent_oids.is_empty());
        assert_eq!(root_baseline.subject, "feat: initial root commit");
        assert_eq!(root_baseline.body.trim(), "Original root body.");
        assert!(root_baseline.can_amend_message_only);

        // 无新增暂存，仅修改提交说明执行 Amend
        let amended_root = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: init_resp.repo_id.clone(),
                subject: "feat: amended root subject".to_string(),
                body: "Updated root body.".to_string(),
                amend: true,
                no_verify: false,
                operation_id: "op-b04-amend-root".to_string(),
                expected_state_version: first_commit.state_version,
                expected_index_version: first_commit.index_version,
            },
        )
        .await
        .expect("message-only amend on root commit must succeed");
        assert_ne!(amended_root.head_oid, first_commit.head_oid);

        let after_root_amend = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: init_resp.repo_id.clone(),
            },
        )
        .await
        .expect("re-read root amend baseline");
        assert!(after_root_amend.is_root_commit);
        assert!(after_root_amend.parent_oids.is_empty());
        assert_eq!(after_root_amend.subject, "feat: amended root subject");
        assert_eq!(after_root_amend.body.trim(), "Updated root body.");
        assert_eq!(
            fs::read(root_repo_dir.join("seed.txt")).expect("read seed.txt after amend"),
            b"root payload\n"
        );
        assert!(commands::repo_close_in_state(&state, init_resp.repo_id)
            .await
            .expect("close root amend repo"));

        // 2. 已推送上游 -> 本地新提交 -> 合并提交 Amend 基线与父关系保留校验
        let dual_snap = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-b04-dual"),
            None,
        )
        .await
        .expect("open dual clone_a");

        // 初始基线提交已推送到 origin/main
        let pushed_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: dual_snap.repo_id.clone(),
            },
        )
        .await
        .expect("get pushed amend baseline");
        assert!(
            pushed_base.is_pushed_to_upstream,
            "HEAD pushed to origin/main must set is_pushed_to_upstream=true"
        );
        assert!(pushed_base.upstream_ref.is_some());

        // 新增本地未推送提交后 is_pushed_to_upstream 应为 false
        let _local_oid = dual.commit_in_a(
            "unpushed.txt",
            b"local only\n",
            "feat: local unpushed commit",
        );
        let _ = commands::repo_get_snapshot_in_state(&state, dual_snap.repo_id.clone())
            .await
            .expect("refresh snapshot after external local commit");
        let unpushed_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: dual_snap.repo_id.clone(),
            },
        )
        .await
        .expect("get unpushed amend baseline");
        assert!(!unpushed_base.is_pushed_to_upstream);
        assert!(!unpushed_base.is_root_commit);
        assert!(!unpushed_base.is_merge_commit);

        // 构造合并提交后校验 is_merge_commit=true 且仅改说明 Amend 仍保留双父提交
        let (_merge_oid, orig_parents) = dual.create_merge_commit_in_a(
            "feat/11a-b04-merge",
            "b04_feat.txt",
            b"feat\n",
            "b04_main.txt",
            b"main\n",
            "merge: b04 merge commit",
        );
        let refreshed_merge =
            commands::repo_get_snapshot_in_state(&state, dual_snap.repo_id.clone())
                .await
                .expect("refresh after merge commit");
        let merge_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: dual_snap.repo_id.clone(),
            },
        )
        .await
        .expect("get merge amend baseline");
        assert!(merge_base.is_merge_commit);
        assert_eq!(merge_base.parent_oids, orig_parents);

        let amended_merge = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: dual_snap.repo_id.clone(),
                subject: "merge: b04 amended merge subject".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-b04-amend-merge".to_string(),
                expected_state_version: refreshed_merge.state_version,
                expected_index_version: refreshed_merge.index_version,
            },
        )
        .await
        .expect("message-only amend on merge commit must preserve both parents");
        assert_ne!(amended_merge.head_oid, refreshed_merge.head_oid);

        let after_merge_amend = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: dual_snap.repo_id.clone(),
            },
        )
        .await
        .expect("re-read merge amend baseline");
        assert!(after_merge_amend.is_merge_commit);
        assert_eq!(after_merge_amend.parent_oids, orig_parents);
        assert_eq!(
            after_merge_amend.subject,
            "merge: b04 amended merge subject"
        );

        assert!(commands::repo_close_in_state(&state, dual_snap.repo_id)
            .await
            .expect("close dual clone_a"));
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// 测试 11A.3 `repo_init` 端到端接线（含默认分支、自定义分支、watcher 挂载、隔离 smoke 调度与非法参数拒收）
#[test]
fn wave_11a_repo_init_command_watcher_and_smoke_wiring() {
    let app_data_fixture = IsolatedAppDataFixture::new("init");
    let tmp = ExclusiveTempDir::new_or_panic("turret-11a-init");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let main_target = tmp.path().join("init-main");
    let trunk_target = tmp.path().join("init-trunk");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let resp = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: main_target.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-11a-init-main".to_string(),
            },
        )
        .await
        .expect("repo_init_in_state main must succeed");
        assert_eq!(resp.default_branch, "main");
        assert_eq!(resp.snapshot.repo_id, resp.repo_id);
        assert_eq!(resp.snapshot.head_kind, HeadKind::Unborn);
        assert!(main_target.join(".git").exists());
        assert!(state.repo_manager.get_handle(&resp.repo_id).is_ok());
        assert!(state
            .watcher_registry
            .get_watcher(&resp.repo_id)
            .is_some_and(|w| w.is_running()));
        assert!(commands::repo_close_in_state(&state, resp.repo_id)
            .await
            .expect("close init-main"));

        // 通过隔离 dispatch_ipc_smoke 验证自定义默认分支 "trunk" 与同一隔离 AppState 内的关闭闭环
        let smoke_init = dispatch_ipc_smoke(
            "repo_init",
            json!({
                "request": {
                    "targetPath": trunk_target.to_string_lossy(),
                    "defaultBranch": "trunk",
                    "operationId": "op-11a-init-trunk"
                }
            }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("dispatch_ipc_smoke repo_init trunk");
        assert_eq!(smoke_init["defaultBranch"], json!("trunk"));
        let trunk_repo_id = smoke_init["repoId"]
            .as_str()
            .expect("smoke init repoId")
            .to_string();
        let smoke_closed = dispatch_ipc_smoke(
            "repo_close",
            json!({ "repoId": trunk_repo_id }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("close init-trunk via isolated dispatch_ipc_smoke");
        assert_eq!(smoke_closed, json!(true));

        // 选项注入分支名必须被拒收
        let bad_branch_err = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: tmp
                    .path()
                    .join("init-bad-branch")
                    .to_string_lossy()
                    .into_owned(),
                default_branch: Some("--evil-flag".to_string()),
                operation_id: "op-11a-init-bad".to_string(),
            },
        )
        .await
        .expect_err("leading dash default_branch must be rejected");
        assert_eq!(bad_branch_err.code, AppErrorCode::InvalidInput);
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// 测试 b08（11A.3 `repo_clone` + `repo_clone_cancel` + R1-P0-02 + P2-01 + P2-03）：
/// - 本地真实多提交裸远端克隆通过 `repo_clone_with_sink_in_state` 收集并校验有序 `CloneStreamFrame` 与唯一终态帧；
/// - 已有非空目标目录哨兵文件绝不被删除或覆盖，且严格返回 `InvalidInput`；
/// - P2-01 拆分为两个严格确定性取消场景：
///   1. 传输阶段观测到真实进度帧后取消：必须 `accepted == true`、恰好 1 个 `Cancelled` 终态、未登记且无目标目录；
///   2. 确认进入 `Delivering` 后取消：必须 `accepted == false`、`already_terminal == true`，并最终完成交付（恰好 1 个 `Completed` 终态）。
#[test]
fn wave_11a_b08_repo_clone_streaming_frames_existing_dir_guard_and_cancel() {
    let app_data_fixture = IsolatedAppDataFixture::new("b08");
    let slow = SlowTransportFixture::new("11a-b08");
    let work_tmp = ExclusiveTempDir::new_or_panic("turret-11a-b08-targets");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // 1. 正常克隆并采集全部流式帧：严格校验帧合法性、seq 递增与唯一 Completed 终态帧
        let ok_target = work_tmp.path().join("cloned-ok");
        let frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let frames_cb = Arc::clone(&frames);

        let clone_resp = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: slow.remote_url(),
                target_path: ok_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11a-b08-ok".to_string(),
            },
            move |frame| {
                frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect("repo_clone_with_sink_in_state from local bare remote must succeed");

        assert_eq!(clone_resp.operation_id, "op-11a-b08-ok");
        assert_eq!(clone_resp.terminal_kind, CloneTerminalKind::Completed);
        assert_eq!(clone_resp.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(clone_resp.retained_temp_path.is_none());
        let cloned_repo_id = clone_resp
            .repo_id
            .clone()
            .expect("completed clone must return repo_id");
        assert!(ok_target.join(".git").is_dir());
        assert_eq!(
            slow.read_target_head_oid(&ok_target),
            slow.remote_head_oid()
        );
        assert!(state.repo_manager.get_handle(&cloned_repo_id).is_ok());
        assert!(state
            .watcher_registry
            .get_watcher(&cloned_repo_id)
            .is_some_and(|w| w.is_running()));

        let captured = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(!captured.is_empty(), "clone must emit stream frames");
        let mut prev_seq = 0u64;
        let mut terminal_count = 0usize;
        for frame in &captured {
            validate_clone_stream_frame(frame)
                .unwrap_or_else(|err| panic!("invalid CloneStreamFrame {frame:?}: {err}"));
            let seq = match frame {
                CloneStreamFrame::Progress { seq, .. } => *seq,
                CloneStreamFrame::Completed { seq, .. }
                | CloneStreamFrame::Failed { seq, .. }
                | CloneStreamFrame::Cancelled { seq, .. } => {
                    terminal_count += 1;
                    *seq
                }
            };
            assert!(
                seq > prev_seq,
                "CloneStreamFrame seq must strictly increase"
            );
            prev_seq = seq;
        }
        assert_eq!(
            terminal_count, 1,
            "clone stream must contain strictly one terminal frame"
        );
        match captured.last().expect("last frame") {
            CloneStreamFrame::Completed {
                operation_id,
                repo_id,
                ..
            } => {
                assert_eq!(operation_id, "op-11a-b08-ok");
                assert_eq!(repo_id, &cloned_repo_id);
            }
            other => panic!("expected final frame to be Completed, got {other:?}"),
        }

        // 已完成的 operation_id 调用 repo_clone_cancel 必须幂等非接受且 already_terminal == true
        let cancel_completed = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: "op-11a-b08-ok".to_string(),
        })
        .await
        .expect("cancel after completion must succeed idempotently");
        assert_eq!(cancel_completed.operation_id, "op-11a-b08-ok");
        assert!(!cancel_completed.accepted);
        assert!(cancel_completed.already_terminal);
        assert_eq!(
            cancel_completed.cleanup_status,
            CloneCleanupStatus::NotNeeded
        );
        assert!(cancel_completed.retained_temp_path.is_none());

        assert!(commands::repo_close_in_state(&state, cloned_repo_id)
            .await
            .expect("close cloned repo"));

        // 2. 已有非空目标目录保护：克隆必须返回 InvalidInput 拒绝覆盖，且哨兵文件字节级完好
        let existing_target = work_tmp.path().join("existing-sentinel-dir");
        let sentinel_file = existing_target.join("keep_me.txt");
        let sentinel_bytes = b"DO NOT DELETE OR OVERWRITE SENTINEL\n";
        fs::create_dir_all(&existing_target).expect("create existing target dir");
        fs::write(&sentinel_file, sentinel_bytes).expect("write sentinel file");

        let existing_err = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: slow.remote_url(),
                target_path: existing_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11a-b08-existing".to_string(),
            },
            |_frame| {},
        )
        .await
        .expect_err("existing non-empty target must fail with InvalidInput");
        assert_eq!(existing_err.code, AppErrorCode::InvalidInput);
        assert!(existing_target.is_dir());
        assert_eq!(
            fs::read(&sentinel_file).expect("sentinel file must remain intact"),
            sentinel_bytes
        );

        // 3a. P2-01 场景 1（传输阶段确定性取消）：通过限速 upload-pack 在观测到真实进度帧后取消
        let ctrl_dir = work_tmp.path().join("slow-pack-ctrl");
        fs::create_dir_all(&ctrl_dir).expect("create slow pack control dir");
        let env_state = EnvFixState::new();
        let python_bin = resolve_python3_for_test(&env_state);
        let git_bin = env_state.resolve_git_program(None);
        let slow_script = ctrl_dir.join("slow_upload_pack.py");
        fs::write(&slow_script, DETERMINISTIC_SLOW_UPLOAD_PACK_PY.as_bytes())
            .expect("write slow_upload_pack.py");
        fs::write(
            ctrl_dir.join("slow_pack_cfg.json"),
            serde_json::to_vec_pretty(&json!({
                "gitBin": git_bin,
                "chunkSize": 1024,
                "delayMs": 45
            }))
            .expect("encode slow_pack_cfg.json"),
        )
        .expect("write slow_pack_cfg.json");

        let canonical_script =
            fs::canonicalize(&slow_script).unwrap_or_else(|_| slow_script.clone());
        let script_git_path =
            normalize_os_path(&canonical_script.to_string_lossy(), current_platform()).git_path;
        let python_git_path =
            normalize_os_path(&python_bin.to_string_lossy(), current_platform()).git_path;
        let upload_pack_cmd = format!(
            "{} {}",
            sh_single_quote_token(&python_git_path),
            sh_single_quote_token(&script_git_path)
        );

        let transfer_target = work_tmp.path().join("cloned-cancel-transfer");
        let transfer_op_id = "op-11a-b08-cancel-transfer".to_string();
        let transfer_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let transfer_frames_cb = Arc::clone(&transfer_frames);
        let saw_transfer_progress = Arc::new(AtomicBool::new(false));
        let saw_transfer_cb = Arc::clone(&saw_transfer_progress);
        let progress_notify = Arc::new(tokio::sync::Notify::new());
        let progress_notify_cb = Arc::clone(&progress_notify);
        let repo_mgr_for_transfer = Arc::clone(&state.repo_manager);
        let open_ids_before_transfer: HashSet<String> = state
            .repo_manager
            .list_open_repo_ids()
            .into_iter()
            .collect();

        let transfer_req = CloneRepoRequest {
            remote_url: slow.remote_url(),
            target_path: transfer_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: transfer_op_id.clone(),
        };
        let transfer_hooks = CloneTestHooks {
            env_state: Some(env_state),
            extra_clone_args: vec![
                OsString::from("--no-local"),
                OsString::from(format!("--upload-pack={upload_pack_cmd}")),
            ],
            ..Default::default()
        };

        let transfer_task = tokio::spawn(async move {
            clone_repo_with_test_hooks(
                repo_mgr_for_transfer.as_ref(),
                transfer_req,
                move |frame| {
                    let is_transfer_progress = matches!(
                        frame,
                        CloneStreamFrame::Progress {
                            phase: ClonePhase::Enumerating
                                | ClonePhase::Counting
                                | ClonePhase::Compressing
                                | ClonePhase::Receiving,
                            ..
                        }
                    );
                    transfer_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                    if is_transfer_progress && !saw_transfer_cb.swap(true, Ordering::SeqCst) {
                        progress_notify_cb.notify_one();
                    }
                },
                transfer_hooks,
            )
            .await
        });

        // 确定性等待至少 1 帧真实传输阶段 Progress 到达后再发起取消
        if !saw_transfer_progress.load(Ordering::SeqCst) {
            tokio::time::timeout(Duration::from_secs(15), progress_notify.notified())
                .await
                .expect("timed out waiting for real transfer-phase CloneStreamFrame::Progress");
        }
        assert!(
            saw_transfer_progress.load(Ordering::SeqCst),
            "must observe real transfer progress before cancelling"
        );

        let transfer_cancel = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: transfer_op_id.clone(),
        })
        .await
        .expect("transfer-phase repo_clone_cancel must succeed");
        assert_eq!(transfer_cancel.operation_id, transfer_op_id);
        assert!(
            transfer_cancel.accepted,
            "transfer-phase cancel must be accepted"
        );
        assert!(!transfer_cancel.already_terminal);
        assert_eq!(transfer_cancel.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(transfer_cancel.retained_temp_path.is_none());

        let transfer_resp = transfer_task
            .await
            .expect("join transfer-phase clone task")
            .expect("transfer-phase cancelled clone returns structured Cancelled response");
        assert_eq!(transfer_resp.operation_id, transfer_op_id);
        assert_eq!(transfer_resp.terminal_kind, CloneTerminalKind::Cancelled);
        assert!(transfer_resp.repo_id.is_none());
        assert!(transfer_resp.worktree_path.is_none());
        assert_eq!(transfer_resp.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(transfer_resp.retained_temp_path.is_none());
        assert!(
            !transfer_target.exists(),
            "cancelled clone must never create target directory"
        );
        let open_ids_after_transfer: HashSet<String> = state
            .repo_manager
            .list_open_repo_ids()
            .into_iter()
            .collect();
        assert_eq!(
            open_ids_after_transfer, open_ids_before_transfer,
            "cancelled clone must not register any repository in RepoManager"
        );

        let captured_transfer = transfer_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut prev_transfer_seq = 0u64;
        let mut transfer_terminals = 0usize;
        for frame in &captured_transfer {
            validate_clone_stream_frame(frame)
                .unwrap_or_else(|err| panic!("invalid transfer cancel frame {frame:?}: {err}"));
            let seq = match frame {
                CloneStreamFrame::Progress { seq, .. } => *seq,
                CloneStreamFrame::Completed { seq, .. }
                | CloneStreamFrame::Failed { seq, .. }
                | CloneStreamFrame::Cancelled { seq, .. } => {
                    transfer_terminals += 1;
                    *seq
                }
            };
            assert!(seq > prev_transfer_seq);
            prev_transfer_seq = seq;
        }
        assert_eq!(
            transfer_terminals, 1,
            "transfer cancel must emit strictly 1 terminal frame: {captured_transfer:?}"
        );
        assert!(
            matches!(
                captured_transfer.last(),
                Some(CloneStreamFrame::Cancelled {
                    cleanup_status: CloneCleanupStatus::Cleaned,
                    retained_temp_path: None,
                    ..
                })
            ),
            "transfer cancel final frame must be Cancelled(Cleaned): {captured_transfer:?}"
        );

        // 3b. P2-01 场景 2（Delivering 不可逆阶段确定性取消）：通过 before_deliver_hook 同步屏障卡住交付阶段后取消
        let deliver_target = work_tmp.path().join("cloned-cancel-delivering");
        let deliver_op_id = "op-11a-b08-cancel-delivering".to_string();
        let deliver_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let deliver_frames_cb = Arc::clone(&deliver_frames);
        let (entered_deliver_tx, entered_deliver_rx) = mpsc::channel::<()>();
        let (release_deliver_tx, release_deliver_rx) = mpsc::channel::<()>();

        let deliver_hooks = CloneTestHooks {
            before_deliver_hook: Some(Box::new(move |_target: &Path| {
                let _ = entered_deliver_tx.send(());
                let _ = release_deliver_rx.recv_timeout(Duration::from_secs(10));
            })),
            ..Default::default()
        };
        let repo_mgr_for_deliver = Arc::clone(&state.repo_manager);
        let deliver_req = CloneRepoRequest {
            remote_url: slow.remote_url(),
            target_path: deliver_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: deliver_op_id.clone(),
        };

        let deliver_task = tokio::spawn(async move {
            clone_repo_with_test_hooks(
                repo_mgr_for_deliver.as_ref(),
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

        // 等待确认已进入 Delivering 不可逆阶段
        tokio::task::spawn_blocking(move || {
            entered_deliver_rx.recv_timeout(Duration::from_secs(15))
        })
        .await
        .expect("join delivering barrier wait")
        .expect("timed out waiting to enter Delivering phase");

        let deliver_cancel = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: deliver_op_id.clone(),
        })
        .await
        .expect("delivering-phase repo_clone_cancel must return structured refusal");
        assert_eq!(deliver_cancel.operation_id, deliver_op_id);
        assert!(
            !deliver_cancel.accepted,
            "cancel after entering Delivering must be rejected (accepted=false)"
        );
        assert!(deliver_cancel.already_terminal);
        assert_eq!(deliver_cancel.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(deliver_cancel.retained_temp_path.is_none());

        // 放行 Delivering 屏障，验证交付正常完成并产出恰好 1 个 Completed 终态帧
        let _ = release_deliver_tx.send(());
        let deliver_resp = deliver_task
            .await
            .expect("join delivering-phase clone task")
            .expect("delivering clone must complete cleanly after rejected cancel");
        assert_eq!(deliver_resp.operation_id, deliver_op_id);
        assert_eq!(deliver_resp.terminal_kind, CloneTerminalKind::Completed);
        assert_eq!(deliver_resp.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(deliver_resp.retained_temp_path.is_none());
        let delivered_repo_id = deliver_resp
            .repo_id
            .clone()
            .expect("completed delivering clone must return repo_id");
        assert!(deliver_resp.worktree_path.is_some());
        assert!(deliver_target.join(".git").is_dir());
        assert_eq!(
            slow.read_target_head_oid(&deliver_target),
            slow.remote_head_oid()
        );
        assert!(state.repo_manager.get_handle(&delivered_repo_id).is_ok());

        let captured_deliver = deliver_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(
            captured_deliver.iter().any(|f| matches!(
                f,
                CloneStreamFrame::Progress {
                    phase: ClonePhase::Delivering,
                    ..
                }
            )),
            "delivering stream must emit Delivering progress frame: {captured_deliver:?}"
        );
        let mut prev_deliver_seq = 0u64;
        let mut deliver_terminals = 0usize;
        for frame in &captured_deliver {
            validate_clone_stream_frame(frame)
                .unwrap_or_else(|err| panic!("invalid delivering frame {frame:?}: {err}"));
            let seq = match frame {
                CloneStreamFrame::Progress { seq, .. } => *seq,
                CloneStreamFrame::Completed { seq, .. }
                | CloneStreamFrame::Failed { seq, .. }
                | CloneStreamFrame::Cancelled { seq, .. } => {
                    deliver_terminals += 1;
                    *seq
                }
            };
            assert!(seq > prev_deliver_seq);
            prev_deliver_seq = seq;
        }
        assert_eq!(
            deliver_terminals, 1,
            "delivering clone must emit strictly 1 terminal frame: {captured_deliver:?}"
        );
        assert!(
            matches!(
                captured_deliver.last(),
                Some(CloneStreamFrame::Completed { repo_id, .. }) if repo_id == &delivered_repo_id
            ),
            "delivering clone final frame must be Completed: {captured_deliver:?}"
        );

        assert!(commands::repo_close_in_state(&state, delivered_repo_id)
            .await
            .expect("close delivered repo"));
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// 测试 11A 中间收口（P1-24 + R1-P0-02 + P2-07）：`repo.open_quickly` 双端原生菜单启用态、快捷键（macOS Cmd+Shift+O / Windows Ctrl+O）、
/// 动作事件定向分发以及 `AppState::open_repo` 异步记录最近仓库与窗口绑定。
#[test]
fn wave_11a_open_quickly_dual_platform_shortcuts_action_dispatch_and_repo_open_wiring() {
    let app_data_fixture = IsolatedAppDataFixture::new("open-quickly");

    // 1. 双端原生菜单规范校验（纯运行时 PlatformTarget，零 #[cfg(target_os)]）
    for (target, expected_shortcut) in [
        (PlatformTarget::MacOs, "Cmd+Shift+O"),
        (PlatformTarget::Windows, "Ctrl+O"),
    ] {
        let spec = build_native_menu_spec(target);
        let all_ids = spec.collect_action_ids();
        assert_eq!(all_ids.len(), 43);

        let file_group = spec
            .groups
            .iter()
            .find(|g| g.title == "File")
            .expect("File menu group");
        let open_quickly = file_group
            .entries
            .iter()
            .find(|e| e.id.as_deref() == Some("repo.open_quickly"))
            .expect("repo.open_quickly menu entry");
        assert!(
            open_quickly.enabled,
            "repo.open_quickly must be enabled in 11A native menu for {target:?}"
        );
        assert_eq!(
            open_quickly.accelerator.as_deref(),
            Some(expected_shortcut),
            "repo.open_quickly shortcut mismatch for {target:?}"
        );
    }

    // 2. 原生菜单定向投递至聚焦窗口（零广播）
    let windows = [
        ActionTargetWindow {
            label: "main".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: "win-secondary".to_string(),
            focused: true,
        },
    ];
    let mut delivered = Vec::new();
    let delivery = dispatch_native_menu_action_to_targets(
        "repo.open_quickly",
        None,
        &windows,
        |label, envelope| {
            delivered.push((label.to_string(), envelope.clone()));
            Ok(())
        },
    )
    .expect("native menu dispatch for repo.open_quickly must succeed")
    .expect("focused window must receive repo.open_quickly");
    assert_eq!(
        delivery.target_window_label.as_deref(),
        Some("win-secondary")
    );
    assert!(!delivery.used_broadcast_fallback);
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].1.event_name, ACTION_DISPATCH_EVENT);
    assert_eq!(delivered[0].1.payload.action_id, "repo.open_quickly");

    // 3. `action_dispatch_in_state("repo.open_quickly")` 与隔离 `dispatch_ipc_smoke` 发出完整信封
    let captured: Arc<Mutex<Vec<IpcEventEnvelope<ActionDispatchEventPayload>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let captured_cb = Arc::clone(&captured);
    let _listener_guard = ActionListenerGuard(register_action_dispatch_listener(move |env| {
        if env.payload.action_id == "repo.open_quickly" {
            captured_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(env.clone());
        }
        Ok(())
    }));

    let dual = DualCloneFixture::new("11a-open-quickly");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let isolated_state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&isolated_state);

        let direct_res = commands::action_dispatch_in_state(
            &isolated_state,
            "repo.open_quickly".to_string(),
            None,
            Some("main"),
            None,
        )
        .await
        .expect("action_dispatch_in_state repo.open_quickly must succeed");
        assert_eq!(direct_res, None);

        let smoke_res = dispatch_ipc_smoke_in_state(
            &isolated_state,
            "action_dispatch",
            json!({ "actionId": "repo.open_quickly", "repoId": null }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("dispatch_ipc_smoke_in_state action_dispatch repo.open_quickly must succeed");
        assert_eq!(smoke_res, Value::Null);

        let events = captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(
            events.len() >= 2,
            "expected >=2 emitted repo.open_quickly envelopes, got {events:?}"
        );
        for env in &events {
            assert_eq!(env.event_name, ACTION_DISPATCH_EVENT);
            assert_eq!(env.payload.action_id, "repo.open_quickly");
            assert!(!env.payload.invocation_id.is_empty());
        }

        // 4. `AppState::open_repo` 异步记录最近仓库与窗口绑定，且 `close_repo` 干净释放
        let snap = isolated_state
            .open_repo(dual.clone_a_path())
            .await
            .expect("AppState::open_repo must succeed");
        assert!(isolated_state
            .repo_manager
            .window_label_for_repo(&snap.repo_id)
            .is_some());
        let recents_snap = commands::bookmarks_list_in_state(&isolated_state)
            .await
            .expect("list recents after open_repo");
        assert!(
            !recents_snap.recents.is_empty(),
            "open_repo must record recent repository entry"
        );
        assert!(isolated_state
            .close_repo(&snap.repo_id)
            .await
            .expect("AppState::close_repo must succeed"));
        assert!(isolated_state
            .repo_manager
            .window_label_for_repo(&snap.repo_id)
            .is_none());
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// R2 回归测试（P1-01）：两阶段开窗保留位全程覆盖 watcher 启动与窗口创建；
/// 窗口创建期间并发请求必须返回 `ReservedConcurrent` 且不写最近记录；
/// 窗口创建失败必须完整回滚保留位、句柄与 watcher 且零脏最近记录，重试可正常成功。
#[test]
fn wave_11a_r2_p1_01_two_phase_open_reservation_concurrent_and_rollback() {
    let app_data_fixture = IsolatedAppDataFixture::new("r2-p1-01");
    let dual = DualCloneFixture::new("11a-r2-p1-01");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let entered_notify = Arc::new(tokio::sync::Notify::new());
        let entered_flag = Arc::new(AtomicBool::new(false));
        let release_notify = Arc::new(tokio::sync::Notify::new());
        let release_flag = Arc::new(AtomicBool::new(false));

        let state_for_first = state.clone();
        let path_for_first = dual.clone_a_path().to_string_lossy().into_owned();
        let entered_notify_cb = Arc::clone(&entered_notify);
        let entered_flag_cb = Arc::clone(&entered_flag);
        let release_notify_cb = Arc::clone(&release_notify);
        let release_flag_cb = Arc::clone(&release_flag);

        let first_task = tokio::spawn(async move {
            focus_or_open_repo_in_state_with_window_creator(
                &state_for_first,
                WindowFocusRequest {
                    path: path_for_first,
                    preferred_window_label: Some("win-p1-01-alpha".to_string()),
                    request_id: "req-p1-01-first".to_string(),
                },
                move |_window_label, _title| async move {
                    entered_flag_cb.store(true, Ordering::SeqCst);
                    entered_notify_cb.notify_one();
                    while !release_flag_cb.load(Ordering::SeqCst) {
                        release_notify_cb.notified().await;
                    }
                    Err(AppError::internal_error(
                        "simulated WebviewWindow build failure",
                    ))
                },
            )
            .await
        });

        if !entered_flag.load(Ordering::SeqCst) {
            tokio::time::timeout(Duration::from_secs(5), entered_notify.notified())
                .await
                .expect("timed out waiting for create_window hook");
        }

        // 1. 保留位持有期间：同仓别名并发请求必须返回 ReservedConcurrent（绝非假 FocusedExisting）
        let concurrent = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: dual
                    .clone_a_path()
                    .join(".git")
                    .to_string_lossy()
                    .into_owned(),
                preferred_window_label: Some("win-p1-01-concurrent".to_string()),
                request_id: "req-p1-01-concurrent".to_string(),
            },
            None,
        )
        .await
        .expect("concurrent request during opening reservation must return ReservedConcurrent");
        assert_eq!(concurrent.outcome, WindowFocusOutcome::ReservedConcurrent);
        assert_eq!(concurrent.window_label, "win-p1-01-alpha");
        assert!(concurrent.snapshot.is_none());

        // 保留位未提交前，最近打开记录必须为空
        let before_rollback_store = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks before rollback");
        assert!(
            before_rollback_store.recents.is_empty(),
            "uncommitted open reservation must not write recent repository entry"
        );
        let reserved_watcher = state
            .watcher_registry
            .get_watcher(&concurrent.repo_id)
            .expect("watcher should already be running before create_window fails");
        assert!(reserved_watcher.is_running());

        // 2. 触发窗口创建失败，验证完整回滚（保留位/句柄/watcher 清除，且仍无脏最近记录）
        release_flag.store(true, Ordering::SeqCst);
        release_notify.notify_one();
        let first_err = first_task
            .await
            .expect("join first open task")
            .expect_err("simulated window creation failure must propagate error");
        assert_eq!(first_err.code, AppErrorCode::Internal);

        assert!(!reserved_watcher.is_running());
        assert!(state
            .watcher_registry
            .get_watcher(&concurrent.repo_id)
            .is_none());
        assert!(state.repo_manager.get_handle(&concurrent.repo_id).is_err());
        assert!(state
            .repo_manager
            .window_label_for_repo(&concurrent.repo_id)
            .is_none());
        assert!(state
            .repo_manager
            .repo_id_for_window("win-p1-01-alpha")
            .is_none());
        let after_rollback_store = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks after rollback");
        assert!(
            after_rollback_store.recents.is_empty(),
            "rolled-back window creation must leave zero dirty recent entries"
        );

        // 3. 重试开窗成功后才一次性提交绑定与最近记录
        let retried = focus_or_open_repo_in_state_with_window_creator(
            &state,
            WindowFocusRequest {
                path: dual.clone_a_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-p1-01-alpha".to_string()),
                request_id: "req-p1-01-retry".to_string(),
            },
            |_window_label, _title| async { Ok(()) },
        )
        .await
        .expect("retry after rollback must succeed");
        assert_eq!(retried.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(retried.window_label, "win-p1-01-alpha");
        assert!(retried.snapshot.is_some());
        assert!(state
            .watcher_registry
            .get_watcher(&retried.repo_id)
            .is_some_and(|w| w.is_running()));
        let after_commit_store = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks after commit");
        assert_eq!(after_commit_store.recents.len(), 1);

        assert_eq!(
            release_window_resources(&state, "win-p1-01-alpha")
                .await
                .as_deref(),
            Some(retried.repo_id.as_str())
        );
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// R2 回归测试（P1-03 + P1-04）：
/// - `repo_open_in_state` 与 `action_dispatch_in_state("file.open_repo")` 按调用方真实窗口标签执行同仓聚焦与窗口切仓释放旧仓资源；
/// - `action_dispatch_in_state("window.bound_repo_snapshot[:<label>]")` 按调用方窗口标签返回绑定仓库初始快照，未绑定返回 `None`，跨窗口越权查询返回 `InvalidInput`。
#[test]
fn wave_11a_r2_p1_03_p1_04_window_switch_focus_existing_and_bound_repo_snapshot() {
    let app_data_fixture = IsolatedAppDataFixture::new("r2-p1-03-04");
    let dual = DualCloneFixture::new("11a-r2-p1-03-04");
    let third_tmp = ExclusiveTempDir::new_or_panic("turret-11a-r2-p1-03-third");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let repo_c_dir = third_tmp.path().join("repo-c");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // 先初始化独立第三仓 repo-c 并立即关闭，用于后续 win-1 切仓验证
        let init_c = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: repo_c_dir.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-p1-03-init-c".to_string(),
            },
        )
        .await
        .expect("init repo-c");
        assert!(commands::repo_close_in_state(&state, init_c.repo_id)
            .await
            .expect("close repo-c before switch test"));

        // 1. win-1 打开 clone_a，win-2 打开 clone_b
        let snap_a = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-1"),
            None,
        )
        .await
        .expect("open clone_a in win-1");
        let watcher_a = state
            .watcher_registry
            .get_watcher(&snap_a.repo_id)
            .expect("watcher for clone_a");
        assert!(watcher_a.is_running());

        let snap_b = commands::repo_open_in_state(
            &state,
            dual.clone_b_path().to_string_lossy().into_owned(),
            Some("win-2"),
            None,
        )
        .await
        .expect("open clone_b in win-2");
        let watcher_b = state
            .watcher_registry
            .get_watcher(&snap_b.repo_id)
            .expect("watcher for clone_b");
        assert!(watcher_b.is_running());

        // 2. P1-04：按窗口标签查询绑定仓库初始快照（无后缀用调用方标签，带后缀校验与调用方一致，未绑定返 None，非法/越权返 InvalidInput）
        let bound_win1 = commands::action_dispatch_in_state(
            &state,
            "window.bound_repo_snapshot".to_string(),
            None,
            Some("win-1"),
            None,
        )
        .await
        .expect("query bound snapshot for win-1")
        .expect("win-1 must have bound repo snapshot");
        assert_eq!(bound_win1["windowLabel"], json!("win-1"));
        assert_eq!(bound_win1["repoId"], json!(snap_a.repo_id));
        assert_eq!(bound_win1["snapshot"]["repoId"], json!(snap_a.repo_id));

        let bound_win2 = commands::action_dispatch_in_state(
            &state,
            "window.bound_repo_snapshot:win-2".to_string(),
            None,
            Some("win-2"),
            None,
        )
        .await
        .expect("query bound snapshot for win-2 with matching suffix")
        .expect("win-2 must have bound repo snapshot");
        assert_eq!(bound_win2["windowLabel"], json!("win-2"));
        assert_eq!(bound_win2["repoId"], json!(snap_b.repo_id));

        let unbound = commands::action_dispatch_in_state(
            &state,
            "window.bound_repo_snapshot:win-empty".to_string(),
            None,
            Some("win-empty"),
            None,
        )
        .await
        .expect("unbound window query must succeed with None");
        assert_eq!(unbound, None);

        let cross_window_err = commands::action_dispatch_in_state(
            &state,
            "window.bound_repo_snapshot:win-1".to_string(),
            None,
            Some("win-2"),
            None,
        )
        .await
        .expect_err("window querying another window's bound snapshot must fail");
        assert_eq!(cross_window_err.code, AppErrorCode::InvalidInput);

        let blank_label_err = commands::action_dispatch_in_state(
            &state,
            "window.bound_repo_snapshot:   ".to_string(),
            None,
            Some("win-1"),
            None,
        )
        .await
        .expect_err("blank window.bound_repo_snapshot label must fail");
        assert_eq!(blank_label_err.code, AppErrorCode::InvalidInput);

        // 3. P1-03：从 win-2 打开已被 win-1 占用的 clone_a -> 聚焦已有 win-1，不抢占 win-1 归属亦不破坏 win-2 的 clone_b
        let focused_from_win2 = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-2"),
            None,
        )
        .await
        .expect("opening clone_a from win-2 must focus existing win-1");
        assert_eq!(focused_from_win2.repo_id, snap_a.repo_id);
        assert_eq!(
            state
                .repo_manager
                .window_label_for_repo(&snap_a.repo_id)
                .as_deref(),
            Some("win-1")
        );
        assert_eq!(
            state.repo_manager.repo_id_for_window("win-2").as_deref(),
            Some(snap_b.repo_id.as_str())
        );
        assert!(watcher_a.is_running());
        assert!(watcher_b.is_running());

        // 4. P1-03：通过 file.open_repo 在 win-1 切仓至 repo-c -> 释放旧仓 clone_a 的句柄与 watcher，win-2 的 clone_b 保持存活
        commands::action_dispatch_in_state(
            &state,
            "file.open_repo".to_string(),
            Some(repo_c_dir.to_string_lossy().into_owned()),
            Some("win-1"),
            None,
        )
        .await
        .expect("file.open_repo in win-1 must switch to repo-c");

        let new_win1 = commands::action_dispatch_in_state(
            &state,
            "window.bound_repo_snapshot:win-1".to_string(),
            None,
            Some("win-1"),
            None,
        )
        .await
        .expect("query win-1 after switch")
        .expect("win-1 must bind repo-c after switch");
        let repo_c_id = new_win1["repoId"]
            .as_str()
            .expect("win-1 new repoId")
            .to_string();
        assert_ne!(repo_c_id, snap_a.repo_id);
        assert_ne!(repo_c_id, snap_b.repo_id);

        // 旧仓 clone_a 句柄与 watcher 已释放，repo-c 与 clone_b 存活
        assert!(!watcher_a.is_running());
        assert!(state
            .watcher_registry
            .get_watcher(&snap_a.repo_id)
            .is_none());
        assert!(state.repo_manager.get_handle(&snap_a.repo_id).is_err());
        assert!(state.repo_manager.get_handle(&repo_c_id).is_ok());
        assert!(state
            .watcher_registry
            .get_watcher(&repo_c_id)
            .is_some_and(|w| w.is_running()));
        assert!(watcher_b.is_running());

        let _ = release_window_resources(&state, "win-1").await;
        let _ = release_window_resources(&state, "win-2").await;
        assert!(state.repo_manager.list_open_repo_ids().is_empty());
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// R2 回归测试（P1-05 + P1-06）：
/// - `WindowCloseLifecyclePhase::CloseRequested` 绝不提前释放仓库句柄、watcher 或窗口绑定（前端取消关闭后存活窗口完好）；
/// - `WindowCloseLifecyclePhase::Destroyed` 原子摘除会话+句柄+具体代次 watcher 实例；
/// - 立即同路径重开获得新代次 watcher，旧窗口二次清理绝不误停新代次 watcher。
#[test]
fn wave_11a_r2_p1_05_p1_06_close_requested_preserves_resources_and_destroyed_atomic_detach() {
    let app_data_fixture = IsolatedAppDataFixture::new("r2-p1-05-06");
    let dual = DualCloneFixture::new("11a-r2-p1-05-06");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        let open_gen1 = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: dual.clone_a_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-close-life-1".to_string()),
                request_id: "req-life-1".to_string(),
            },
            None,
        )
        .await
        .expect("open repo gen1");
        let watcher_gen1 = state
            .watcher_registry
            .get_watcher(&open_gen1.repo_id)
            .expect("watcher gen1");
        let gen1_number = watcher_gen1.session_generation();
        assert!(watcher_gen1.is_running());

        // 1. CloseRequested 阶段（模拟前端 preventDefault 取消关闭或销毁失败）：严禁释放任何仓库资源
        let close_req_res = handle_window_close_lifecycle(
            &state,
            "win-close-life-1",
            WindowCloseLifecyclePhase::CloseRequested,
        )
        .await;
        assert_eq!(close_req_res, None);
        assert!(watcher_gen1.is_running());
        assert!(state.repo_manager.get_handle(&open_gen1.repo_id).is_ok());
        assert_eq!(
            state
                .repo_manager
                .window_label_for_repo(&open_gen1.repo_id)
                .as_deref(),
            Some("win-close-life-1")
        );
        let still_bound = commands::action_dispatch_in_state(
            &state,
            "window.bound_repo_snapshot:win-close-life-1".to_string(),
            None,
            Some("win-close-life-1"),
            None,
        )
        .await
        .expect("bound snapshot query after CloseRequested");
        assert!(still_bound.is_some());

        // 2. Destroyed 不可撤销阶段：原子摘除会话/句柄/该具体 watcher 实例并等待其彻底停机
        let destroyed_repo = handle_window_close_lifecycle(
            &state,
            "win-close-life-1",
            WindowCloseLifecyclePhase::Destroyed,
        )
        .await;
        assert_eq!(destroyed_repo.as_deref(), Some(open_gen1.repo_id.as_str()));
        assert!(!watcher_gen1.is_running());
        assert!(state
            .watcher_registry
            .get_watcher(&open_gen1.repo_id)
            .is_none());
        assert!(state.repo_manager.get_handle(&open_gen1.repo_id).is_err());

        // 3. 同路径立即重开获得新代次 watcher；再次针对旧窗口标签触发 Destroyed 绝不误停新代次 watcher
        let open_gen2 = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: dual.clone_a_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-close-life-2".to_string()),
                request_id: "req-life-2".to_string(),
            },
            None,
        )
        .await
        .expect("reopen same repo gen2");
        let watcher_gen2 = state
            .watcher_registry
            .get_watcher(&open_gen2.repo_id)
            .expect("watcher gen2");
        assert!(watcher_gen2.is_running());
        assert!(
            watcher_gen2.session_generation() > gen1_number,
            "reopened session generation ({}) must strictly exceed closed generation ({gen1_number})",
            watcher_gen2.session_generation()
        );

        assert_eq!(
            handle_window_close_lifecycle(
                &state,
                "win-close-life-1",
                WindowCloseLifecyclePhase::Destroyed,
            )
            .await,
            None
        );
        assert!(
            watcher_gen2.is_running(),
            "stale window destroy must never stop reopened generation watcher"
        );
        assert!(state.repo_manager.get_handle(&open_gen2.repo_id).is_ok());

        // 清理新窗口
        assert_eq!(
            handle_window_close_lifecycle(
                &state,
                "win-close-life-2",
                WindowCloseLifecyclePhase::Destroyed,
            )
            .await
            .as_deref(),
            Some(open_gen2.repo_id.as_str())
        );
        assert!(!watcher_gen2.is_running());
    });

    app_data_fixture.assert_isolated_unchanged();
}
