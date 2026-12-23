//! 波次 11B.4 端到端集成测试（b05 + b06）：
//! 覆盖远程同步 Fetch（含 `--prune` 与工作区/HEAD 零改动）、Pull Merge / Pull `--rebase`（正常合入与分叉冲突 StatusBanner 接管及 `execute_operation_exit` Abort/Continue 恢复）、
//! Push（普通推送、无上游 Publish + `set_upstream`、非快进拒推绝不自动强推、本地 Hook 遵循）、
//! 前台交互认证（受控 `GIT_ASKPASS` 允许/拒绝/等待中取消零孤儿进程）与 `NonInteractive` 阻断、
//! 单仓串行写队列与过期 `expected_state_version` 门禁、以及宿主 `~/.gitconfig` 只读审计与全隔离诱饵 `bookmarks.json` 守卫。
//!
//! 严格红线：零平台条件编译分支、零 `tokio::select!`/`tokio::join!`/`tokio::try_join!`、全量隔离临时目录与隔离 gitconfig。

mod support;

use std::collections::HashMap;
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
use support::m11_fixtures::{
    BareRemoteFixture, CloneSide, DualCloneFixture, IsolatedGitConfigFixture, SlowTransportFixture,
};
use turret_lib::env_fix::EnvFixState;
use turret_lib::git::cli_writer::{
    active_sync_operation_count, cancel_sync, execute_operation_exit, fetch_remote_with_env,
    pull_remote_with_env, push_remote_with_env, stage_paths, OperationExitRequest,
};
use turret_lib::git::state::OperationExitAction;
use turret_lib::ipc::{
    validate_sync_stream_frame, AppErrorCode, FetchRequest, ListRefsRequest, PullRequest,
    PullStrategy, PushRequest, RepoOperationKind, StagePathsRequest, SyncAuthMode, SyncStreamFrame,
};
use turret_lib::platform::{
    build_git_command_spec, build_std_command_os, current_platform, default_git_program,
    is_executable_file, is_process_alive, normalize_os_path, set_executable_permissions, AuthMode,
    ExclusiveTempDir, OsCommandSpec, PathResolutionMode, PlatformTarget,
};
use turret_lib::{cancel_repo_operation, commands, AppState, OperationCancelStatus};

/// 构造多线程 Tokio 运行时（项目未启用 tokio `macros` feature，严禁使用 `tokio::select!` / `tokio::join!`）
fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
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

/// 隔离诱饵书签文件只读摘要（仅记录存在性、字节长度与 SHA-256 哈希，断言失败时严禁输出完整书签字节）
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

/// 将任意绝对路径规范化用于夹具目录边界校验（允许末端目录尚未创建）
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

/// R1-P0-02 / I-R2-P1-06 全隔离应用数据诱饵守卫与独立 `decoy-home/.gitconfig` 哈希审计（零真实应用数据与真实宿主 `~/.gitconfig` 访问）：
/// - 在独立临时夹具根下创建互不相交的 `active-app-data`、`decoy-app-data/bookmarks.json` 与 `decoy-home/.gitconfig`；
/// - 仅按长度与 SHA-256 哈希核验诱饵书签文件与诱饵 `.gitconfig` 未发生任何变化，并断言测试 `AppState` 实际数据路径始终落在夹具根内。
struct IsolatedSyncAppDataFixture {
    _root_guard: ExclusiveTempDir,
    fixture_root: PathBuf,
    active_data_dir: PathBuf,
    decoy_data_dir: PathBuf,
    decoy_bookmarks_path: PathBuf,
    decoy_digest_before: DecoyBookmarksDigest,
    decoy_gitconfig_path: PathBuf,
    decoy_gitconfig_before: support::m11_fixtures::HostGitConfigAuditSnapshot,
}

impl IsolatedSyncAppDataFixture {
    fn new(label: &str) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-wave11b-iso-{label}"));
        let fixture_root =
            fs::canonicalize(root_guard.path()).unwrap_or_else(|_| root_guard.path().to_path_buf());
        let active_data_dir = fixture_root.join("active-app-data");
        let decoy_data_dir = fixture_root.join("decoy-app-data");
        let decoy_home_dir = fixture_root.join("decoy-home");
        fs::create_dir_all(&active_data_dir).expect("create isolated active app-data dir");
        fs::create_dir_all(&decoy_data_dir).expect("create isolated decoy app-data dir");
        fs::create_dir_all(&decoy_home_dir).expect("create isolated decoy home dir");

        let decoy_bookmarks_path = decoy_data_dir.join("bookmarks.json");
        let decoy_payload = serde_json::json!({
            "schemaVersion": 1,
            "folders": [{
                "id": "decoy-folder-11b",
                "name": format!("Decoy Sync Folder ({label})"),
                "parentId": null,
                "sortOrder": 0
            }],
            "bookmarks": [{
                "id": "decoy-bookmark-11b",
                "name": "Decoy Protected Sync Repo",
                "worktreePath": "/decoy/nonexistent/sync-repo",
                "canonicalGitDirPath": "/decoy/nonexistent/sync-repo/.git",
                "folderId": "decoy-folder-11b",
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

        let decoy_gitconfig_path = decoy_home_dir.join(".gitconfig");
        fs::write(
            &decoy_gitconfig_path,
            b"[user]\n\tname = Decoy Sync GitConfig\n\temail = decoy-sync@invalid.local\n",
        )
        .expect("write isolated decoy .gitconfig");
        let decoy_gitconfig_before =
            support::m11_fixtures::audit_gitconfig_file_readonly(&decoy_gitconfig_path)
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
        }
    }

    /// 构造与 active/decoy 均隔离的独立 Git 配置环境变量与固定提交时间（RES-R1-P1-04 裁定三 & P2-01）
    fn isolated_git_envs(&self) -> Vec<(OsString, OsString)> {
        let iso_root = self.fixture_root.join("isolated-git-env");
        fs::create_dir_all(&iso_root).expect("create wave11b isolated git env root");
        build_isolated_extra_envs(&iso_root, None)
    }

    /// 构造在首次仓库开仓扫描前即已注入完整隔离 Git 环境的 `AppState`（RES-R1-P1-04）
    fn new_isolated_app_state(&self) -> AppState {
        self.new_isolated_app_state_with_env(EnvFixState::new())
    }

    /// 使用指定 `EnvFixState` 构造已注入完整隔离 Git 环境的 `AppState`
    fn new_isolated_app_state_with_env(&self, env_state: EnvFixState) -> AppState {
        let state = AppState::with_env_and_data_dir(env_state, &self.active_data_dir);
        state.set_git_env_overrides(self.isolated_git_envs());
        self.assert_state_confined(&state);
        state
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

        let decoy_gitconfig_after =
            support::m11_fixtures::audit_gitconfig_file_readonly(&self.decoy_gitconfig_path)
                .expect("audit isolated decoy .gitconfig after test");
        assert_eq!(
            decoy_gitconfig_after, self.decoy_gitconfig_before,
            "isolated decoy .gitconfig must remain byte-for-byte unchanged during sync tests"
        );
    }
}

/// POSIX shell（含 Git for Windows 内置 `sh`）单引号安全转义
fn sh_single_quote_token(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

/// 剥离 Windows 扩展长度前缀 `\\?\` / `\\?\UNC\`（零平台条件编译）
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

/// 解析本机可用的 Python 3 解释器路径（纯运行时跨平台查找，零 `#[cfg]`）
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
    panic!("unable to locate python3 executable for wave_11b tests");
}

/// 构造完全隔离宿主 `~/.gitconfig` 的子进程环境变量集合（用于 `*_with_env` 注入）
fn build_isolated_extra_envs(
    isolation_root: &Path,
    global_gitconfig: Option<&Path>,
) -> Vec<(OsString, OsString)> {
    let home_dir = isolation_root.join("sync-home");
    let xdg_dir = isolation_root.join("sync-xdg");
    let default_global = isolation_root.join("sync-global.gitconfig");
    let system_cfg = isolation_root.join("sync-system.gitconfig");

    fs::create_dir_all(&home_dir).expect("create sync isolated home");
    fs::create_dir_all(&xdg_dir).expect("create sync isolated xdg");
    if !default_global.exists() {
        fs::write(&default_global, b"").expect("create sync global gitconfig");
    }
    if !system_cfg.exists() {
        fs::write(&system_cfg, b"").expect("create sync system gitconfig");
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
            OsString::from("1700000000 +0000"),
        ),
        (
            OsString::from("GIT_COMMITTER_DATE"),
            OsString::from("1700000000 +0000"),
        ),
    ]
}

fn is_readonly_git_subcommand(args: &[&str]) -> bool {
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
        return matches!(
            tok,
            "rev-parse"
                | "ls-files"
                | "symbolic-ref"
                | "show-ref"
                | "log"
                | "status"
                | "diff"
                | "cat-file"
                | "for-each-ref"
                | "ls-tree"
                | "merge-base"
        );
    }
    false
}

/// 在独立隔离环境中执行单条 Git CLI 命令（用于测试夹具准备工作，RES-R1-P2-03 仅由 `build_std_command_os` 剥离一次继承环境）
fn run_isolated_git(cwd: &Path, isolation_root: &Path, args: &[&str]) -> String {
    let extra_envs = build_isolated_extra_envs(isolation_root, None);
    let env_state = EnvFixState::new();
    let readonly = is_readonly_git_subcommand(args);
    let template_spec = build_git_command_spec(
        current_platform(),
        None,
        &[],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let mut final_args = Vec::with_capacity(args.len() + usize::from(readonly));
    if readonly {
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
    // 最后施加后台非交互与只读策略，防止覆盖
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GCM_INTERACTIVE", "never");
    if readonly {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }

    let output = cmd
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

/// 提取 `SyncStreamFrame` 的序列号与 operation_id，统一校验契约、单调递增与唯一终态
fn assert_sync_frame_stream_invariants(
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
        assert_eq!(op_id, expected_op_id, "frame operation_id mismatch");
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
        "sync stream must emit strictly one mutually exclusive terminal frame"
    );
    assert_eq!(
        observed_terminal, expected_terminal,
        "unexpected terminal frame kind for '{expected_op_id}'"
    );
}

// ============================================================================
// 本地纯标准库 Git Smart HTTP Basic-Auth 服务器（用于真实触发 GIT_ASKPASS）
// ============================================================================

/// 纯标准库标准 Base64 编码（用于校验 HTTP Basic Authorization 请求头）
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

/// 基于 `std::net::TcpListener` 的本地真实 Git Smart HTTP + Basic Auth 测试服务器
///
/// 对所有未携带合法 `Authorization: Basic` 请求头的请求返回 `401 Unauthorized`，
/// 从而迫使真实 `git fetch` / `git push` 走系统 `GIT_ASKPASS` 或被 `NonInteractive` 策略阻断。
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
            return Err(std::io::Error::other("HTTP header/chunk line too large"));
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
        let resp = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"TurretSyncTest\"\r\nContent-Type: text/plain\r\nContent-Length: 13\r\nConnection: close\r\n\r\nUnauthorized\n";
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
                if out.status.success() {
                    return Some(out.stdout);
                }
                return None;
            }
            let out = child.wait_with_output().ok()?;
            if out.status.success() {
                Some(out.stdout)
            } else {
                None
            }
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

// ============================================================================
// 跨平台受控 GIT_ASKPASS 测试替身（allow / deny / wait-and-cancel，零 #[cfg]）
// ============================================================================

/// 受控 `GIT_ASKPASS` 替身执行模式（覆盖常规提示与 R1-P2-08 静默等待/拒绝自行清理后代子进程模式）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AskpassMode {
    Allow,
    SilentAllow,
    Deny,
    SilentDeny,
    WaitUntilKilled,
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

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SlowUploadPackPidMarker {
    wrapper_pid: u32,
    upload_pack_pid: u32,
}

const ASKPASS_TEST_PY: &str = r#"import json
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

if mode == "silent_allow":
    # 静默允许：不向 stderr 输出任何等待提示文本，仅向 stdout 返回凭据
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

if mode == "silent_deny":
    # 静默拒绝：不向 stdout/stderr 输出任何文本，直接返回非零退出码
    sys.exit(1)

if mode == "wait":
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
    def cleanup_and_exit(_signum, _frame):
        try:
            child.terminate()
        except OSError:
            pass
        try:
            child.kill()
        except OSError:
            pass
        os._exit(143)
    for sig_name in ("SIGTERM", "SIGINT"):
        sig = getattr(signal, sig_name, None)
        if sig is not None:
            try:
                signal.signal(sig, cleanup_and_exit)
            except (OSError, ValueError):
                pass
    tmp_pid = pid_marker + ".tmp"
    with open(tmp_pid, "w", encoding="utf-8") as f:
        json.dump({"wrapperPid": os.getpid(), "childPid": child.pid}, f)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp_pid, pid_marker)
    sys.stderr.write("[askpass] Waiting for credentials confirmation: " + prompt + "\n")
    sys.stderr.flush()
    time.sleep(60)
    cleanup_and_exit(0, None)

if mode == "silent_wait_uncooperative":
    # R1-P2-08 去自证模式：完全静默（零 stdout/stderr）、忽略 SIGTERM/SIGINT 且绝不自行清理子/孙进程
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

/// 跨平台限速 `git upload-pack` 包装脚本（用于 R1-P2-08 真实增量大对象 Fetch 限速、进度观测与中途取消验证）
const SLOW_SYNC_UPLOAD_PACK_PY: &str = r#"import json
import os
import subprocess
import sys
import threading
import time

try:
    import msvcrt
    msvcrt.setmode(sys.stdin.fileno(), os.O_BINARY)
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
except (ImportError, AttributeError, OSError):
    pass

cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "slow_sync_cfg.json")
with open(cfg_path, "r", encoding="utf-8") as f:
    cfg = json.load(f)

child_env = dict(os.environ)
for k in ("GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_PREFIX"):
    child_env.pop(k, None)

proc = subprocess.Popen(
    [cfg["gitBin"], "upload-pack", *sys.argv[1:]],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    env=child_env,
)

marker_path = cfg["startedMarkerPath"]
tmp_marker = marker_path + ".tmp"
with open(tmp_marker, "w", encoding="utf-8") as mf:
    json.dump({"wrapperPid": os.getpid(), "uploadPackPid": proc.pid}, mf)
    mf.flush()
    os.fsync(mf.fileno())
os.replace(tmp_marker, marker_path)

chunk_size = max(256, int(cfg["chunkSize"]))
delay_sec = max(0.0, float(cfg["delayMs"]) / 1000.0)

def forward_stdin():
    try:
        in_fd = sys.stdin.fileno()
        child_in_fd = proc.stdin.fileno()
        while True:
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
    while True:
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
        if delay_sec > 0.0:
            time.sleep(delay_sec)
except (BrokenPipeError, OSError):
    exit_code = 1
finally:
    try:
        proc.stdout.close()
    except OSError:
        pass
    try:
        proc.stdin.close()
    except OSError:
        pass
    if exit_code == 0:
        rc = proc.wait()
        exit_code = rc if rc is not None else 1

sys.exit(exit_code)
"#;

/// 受控 `GIT_ASKPASS` 替身句柄（自动生成平台包装脚本与标记文件路径）
struct AskpassTestDouble {
    _dir: ExclusiveTempDir,
    wrapper_path: PathBuf,
    invoked_marker_path: PathBuf,
    pid_marker_path: PathBuf,
}

impl AskpassTestDouble {
    fn create(mode: AskpassMode, username: &str, password: &str) -> Self {
        let dir = ExclusiveTempDir::new_or_panic("turret-wave11b-askpass");
        let env_state = EnvFixState::new();
        let python_bin = resolve_python3_for_test(&env_state);

        let py_script = dir.path().join("askpass.py");
        let cfg_path = dir.path().join("askpass_cfg.json");
        let invoked_marker_path = dir.path().join("invoked.marker");
        let pid_marker_path = dir.path().join("pid.marker");

        fs::write(&py_script, ASKPASS_TEST_PY.as_bytes()).expect("write askpass.py");

        let mode_str = match mode {
            AskpassMode::Allow => "allow",
            AskpassMode::SilentAllow => "silent_allow",
            AskpassMode::Deny => "deny",
            AskpassMode::SilentDeny => "silent_deny",
            AskpassMode::WaitUntilKilled => "wait",
            AskpassMode::SilentWaitUncooperative => "silent_wait_uncooperative",
        };
        let cfg = serde_json::json!({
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
// 测试用例 1（b05）：Fetch 含 --prune、ahead/behind 刷新、last_fetch_timestamp_ms 与工作区零修改
// ============================================================================

static WAVE_11B_SERIAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn test_b05_fetch_updates_tracking_refs_ahead_behind_prune_and_preserves_worktree() {
    let _serial = WAVE_11B_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedSyncAppDataFixture::new("b05-fetch");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        let dual = DualCloneFixture::new("b05-fetch");
        let state = app_data_fixture.new_isolated_app_state();

        let initial_snap = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open clone_a in isolated AppState");
        let repo_id = initial_snap.repo_id.clone();
        let head_oid_before = initial_snap
            .head_oid
            .clone()
            .expect("head_oid before fetch");

        // 在 clone_a 制造未暂存工作区脏修改，验证 Fetch 绝不修改工作区或移动 HEAD
        let dirty_file = dual.clone_a_path().join("README.md");
        let dirty_content = b"# Local Unstaged Modification Must Stay Intact\n";
        fs::write(&dirty_file, dirty_content).expect("write unstaged worktree change");

        // 在 clone_b 推送 main 新提交以及一个临时远端分支 feature/ephemeral
        let remote_new_oid = dual.commit_in_b(
            "remote_only.txt",
            b"from clone b\n",
            "feat(b): new remote commit",
        );
        dual.push_b().expect("push clone_b main");

        let mut create_ephemeral =
            dual.git_command(CloneSide::CloneB, &["checkout", "-b", "feature/ephemeral"]);
        assert!(create_ephemeral
            .status()
            .expect("checkout ephemeral")
            .success());
        let _ephemeral_oid = dual.commit_in_b(
            "ephemeral.txt",
            b"temporary branch\n",
            "feat(b): ephemeral branch",
        );
        let mut push_ephemeral = dual.git_command(
            CloneSide::CloneB,
            &["push", "-u", "origin", "feature/ephemeral"],
        );
        assert!(push_ephemeral.status().expect("push ephemeral").success());

        // 1. 执行 prune=false 的 repo_fetch
        let frames_1 = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let frames_1_sink = Arc::clone(&frames_1);
        let snap_before_fetch = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before fetch");

        let fetch_resp = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-b05-fetch-1".to_string(),
                expected_state_version: snap_before_fetch.state_version,
            },
            move |frame| {
                frames_1_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect("repo_fetch must succeed");

        let captured_1 = frames_1.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_sync_frame_stream_invariants(&captured_1, "op-b05-fetch-1", "completed");

        assert!(!fetch_resp.has_conflicts);
        assert!(!fetch_resp.rejected_non_fast_forward);
        assert_eq!(
            fetch_resp.snapshot.head_oid.as_deref(),
            Some(head_oid_before.as_str()),
            "fetch must never advance HEAD"
        );
        assert_eq!(
            fs::read(&dirty_file).expect("read dirty file after fetch"),
            dirty_content,
            "fetch must never modify working tree files"
        );
        assert!(
            fetch_resp.refs.last_fetch_timestamp_ms.is_some(),
            "fetch must refresh FETCH_HEAD last_fetch_timestamp_ms"
        );

        let origin_main = fetch_resp
            .refs
            .remote_branches
            .iter()
            .find(|r| r.short_name == "origin/main")
            .expect("origin/main tracking ref must exist");
        assert_eq!(origin_main.target_oid, remote_new_oid);

        assert!(
            fetch_resp
                .refs
                .remote_branches
                .iter()
                .any(|r| r.short_name == "origin/feature/ephemeral"),
            "origin/feature/ephemeral must appear after fetch"
        );

        let local_main = fetch_resp
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "main")
            .expect("local main branch must exist");
        let ab = local_main
            .ahead_behind
            .expect("local main must report ahead_behind relative to origin/main");
        assert_eq!(ab.ahead, 0);
        assert_eq!(ab.behind, 1);
        assert!(!ab.diverged);

        // 2. 在裸远端删除 feature/ephemeral 后执行 prune=true 的 repo_fetch
        let mut delete_remote_branch = dual.git_command(
            CloneSide::CloneB,
            &["push", "origin", "--delete", "feature/ephemeral"],
        );
        assert!(delete_remote_branch
            .status()
            .expect("delete remote ephemeral branch")
            .success());

        let frames_2 = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let frames_2_sink = Arc::clone(&frames_2);
        let prune_resp = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: true,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b05-fetch-prune".to_string(),
                expected_state_version: fetch_resp.snapshot.state_version,
            },
            move |frame| {
                frames_2_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect("repo_fetch --prune must succeed");

        let captured_2 = frames_2.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_sync_frame_stream_invariants(&captured_2, "op-b05-fetch-prune", "completed");

        assert!(
            !prune_resp
                .refs
                .remote_branches
                .iter()
                .any(|r| r.short_name == "origin/feature/ephemeral"),
            "origin/feature/ephemeral must be pruned when prune=true"
        );
        assert_eq!(
            fs::read(&dirty_file).expect("read dirty file after prune fetch"),
            dirty_content,
            "prune fetch must still preserve working tree"
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// 测试用例 2（b05）：Pull Merge 与 Pull --rebase（正常合入 + 分叉冲突接管与 Abort/Continue 恢复）
// ============================================================================

#[test]
fn test_b05_pull_merge_and_rebase_clean_and_diverged_conflict_takeover_with_exit_recovery() {
    let _serial = WAVE_11B_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedSyncAppDataFixture::new("b05-pull");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        let state = app_data_fixture.new_isolated_app_state();

        // --- 子场景 1：PullStrategy::Merge 干净合入（双端修改不同文件形成合并提交） ---
        {
            let dual = DualCloneFixture::new("b05-pull-merge-clean");
            let setup = dual.setup_ahead_behind(1, 1);
            assert_eq!(setup.ahead, 1);
            assert_eq!(setup.behind, 1);

            let snap = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open merge-clean clone_a");
            let repo_id = snap.repo_id.clone();

            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let frames_sink = Arc::clone(&frames);
            let resp = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b05-pull-merge-clean".to_string(),
                    expected_state_version: snap.state_version,
                },
                move |frame| {
                    frames_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(frame);
                },
            )
            .await
            .expect("clean pull merge must succeed");

            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, "op-b05-pull-merge-clean", "completed");
            assert!(!resp.has_conflicts);
            assert_eq!(resp.snapshot.operation_kind, RepoOperationKind::None);
            let parents = dual.commit_parents(CloneSide::CloneA, "HEAD");
            assert_eq!(
                parents.len(),
                2,
                "PullStrategy::Merge on diverged clean files must create a 2-parent merge commit"
            );

            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        // --- 子场景 2：PullStrategy::Rebase 干净变基（形成线性单 parent 历史） ---
        {
            let dual = DualCloneFixture::new("b05-pull-rebase-clean");
            let setup = dual.setup_ahead_behind(1, 1);
            let remote_tip = setup.b_commits[0].clone();

            let snap = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open rebase-clean clone_a");
            let repo_id = snap.repo_id.clone();

            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let frames_sink = Arc::clone(&frames);
            let resp = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Rebase,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b05-pull-rebase-clean".to_string(),
                    expected_state_version: snap.state_version,
                },
                move |frame| {
                    frames_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(frame);
                },
            )
            .await
            .expect("clean pull --rebase must succeed");

            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, "op-b05-pull-rebase-clean", "completed");
            assert!(!resp.has_conflicts);
            assert_eq!(resp.snapshot.operation_kind, RepoOperationKind::None);
            let parents = dual.commit_parents(CloneSide::CloneA, "HEAD");
            assert_eq!(
                parents,
                vec![remote_tip],
                "PullStrategy::Rebase must replay local commit linearly onto remote tip"
            );

            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        // --- 子场景 3：PullStrategy::Merge 分叉冲突接管 + Abort 恢复 + 二次冲突解决并 Continue 完成 ---
        {
            let dual = DualCloneFixture::new("b05-pull-merge-conflict");
            let conflict = dual.setup_diverged_conflict("conflict_merge.txt");

            let snap = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open merge-conflict clone_a");
            let repo_id = snap.repo_id.clone();
            let handle = state
                .repo_manager
                .get_handle(&repo_id)
                .expect("get handle for merge conflict");

            let resp = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b05-pull-merge-conflict-1".to_string(),
                    expected_state_version: snap.state_version,
                },
                |_| {},
            )
            .await
            .expect("conflicted pull merge must return structured SyncOperationResponse");

            assert!(
                resp.has_conflicts,
                "conflicted pull merge must set has_conflicts=true"
            );
            assert_eq!(
                resp.snapshot.operation_kind,
                RepoOperationKind::Merging,
                "snapshot.operation_kind must accurately enter Merging for StatusBanner takeover"
            );
            assert!(resp.snapshot.conflict_count > 0);
            assert!(resp
                .snapshot
                .conflicted_paths
                .iter()
                .any(|p| p == "conflict_merge.txt"));
            assert!(resp.snapshot.allowed_actions.can_abort_operation);

            // 校验工作区保留冲突现场，绝不暗中清理用户改动
            let conflict_disk = fs::read_to_string(dual.clone_a_path().join("conflict_merge.txt"))
                .expect("read conflicted file on disk");
            assert!(
                conflict_disk.contains("<<<<<<<") && conflict_disk.contains(">>>>>>>"),
                "conflict markers must remain intact in worktree for user resolution"
            );

            // 验证 Abort 恢复到原本地提交
            let after_abort = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-b05-merge-abort")
                    .with_expected_versions(
                        Some(resp.snapshot.state_version),
                        Some(resp.snapshot.index_version),
                    ),
                None,
            )
            .await
            .expect("merge abort via execute_operation_exit must succeed");
            assert_eq!(after_abort.operation_kind, RepoOperationKind::None);
            assert_eq!(after_abort.conflict_count, 0);
            assert_eq!(
                after_abort.head_oid.as_deref(),
                Some(conflict.local_a_oid.as_str())
            );

            // 再次拉取触发冲突 -> 手工解决 + 暂存 -> Continue 完成合并
            let resp_2 = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b05-pull-merge-conflict-2".to_string(),
                    expected_state_version: after_abort.state_version,
                },
                |_| {},
            )
            .await
            .expect("second conflicted pull merge must return structured response");
            assert!(resp_2.has_conflicts);
            assert_eq!(resp_2.snapshot.operation_kind, RepoOperationKind::Merging);

            fs::write(
                dual.clone_a_path().join("conflict_merge.txt"),
                b"header\nresolved merge content\nfooter\n",
            )
            .expect("write resolved merge file");

            let staged_snap = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: repo_id.clone(),
                    paths: vec!["conflict_merge.txt".to_string()],
                    operation_id: "op-b05-merge-stage-resolved".to_string(),
                    expected_state_version: resp_2.snapshot.state_version,
                    expected_index_version: resp_2.snapshot.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved conflict file");
            assert_eq!(staged_snap.conflict_count, 0);
            assert!(staged_snap.allowed_actions.can_continue_operation);

            let after_continue = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Continue, "op-b05-merge-continue")
                    .with_expected_versions(
                        Some(staged_snap.state_version),
                        Some(staged_snap.index_version),
                    ),
                None,
            )
            .await
            .expect("merge continue via execute_operation_exit must succeed");
            assert_eq!(after_continue.operation_kind, RepoOperationKind::None);
            assert_eq!(after_continue.conflict_count, 0);
            assert_eq!(dual.commit_parents(CloneSide::CloneA, "HEAD").len(), 2);

            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        // --- 子场景 4：PullStrategy::Rebase 分叉冲突接管 + Abort 恢复 ---
        {
            let dual = DualCloneFixture::new("b05-pull-rebase-conflict");
            let conflict = dual.setup_diverged_conflict("conflict_rebase.txt");

            let snap = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open rebase-conflict clone_a");
            let repo_id = snap.repo_id.clone();
            let handle = state
                .repo_manager
                .get_handle(&repo_id)
                .expect("get handle for rebase conflict");

            let resp = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Rebase,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b05-pull-rebase-conflict".to_string(),
                    expected_state_version: snap.state_version,
                },
                |_| {},
            )
            .await
            .expect("conflicted pull --rebase must return structured SyncOperationResponse");

            assert!(resp.has_conflicts);
            assert_eq!(
                resp.snapshot.operation_kind,
                RepoOperationKind::Rebasing,
                "snapshot.operation_kind must accurately enter Rebasing for StatusBanner takeover"
            );
            assert!(resp.snapshot.conflict_count > 0);
            assert!(resp.snapshot.allowed_actions.can_abort_operation);

            let after_abort = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-b05-rebase-abort")
                    .with_expected_versions(
                        Some(resp.snapshot.state_version),
                        Some(resp.snapshot.index_version),
                    ),
                None,
            )
            .await
            .expect("rebase abort via execute_operation_exit must succeed");
            assert_eq!(after_abort.operation_kind, RepoOperationKind::None);
            assert_eq!(after_abort.conflict_count, 0);
            assert_eq!(
                after_abort.head_oid.as_deref(),
                Some(conflict.local_a_oid.as_str())
            );

            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// 测试用例 3（b05）：Push 普通推送、无上游 Publish + set_upstream、非快进拒推绝不强推与 Hook 遵循
// ============================================================================

#[test]
fn test_b05_push_normal_publish_set_upstream_and_non_fast_forward_rejection() {
    let _serial = WAVE_11B_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedSyncAppDataFixture::new("b05-push");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        let dual = DualCloneFixture::new("b05-push");
        let env_guard = ExclusiveTempDir::new_or_panic("turret-wave11b-env-push");
        let state = app_data_fixture.new_isolated_app_state();

        let snap_0 = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open clone_a for push test");
        let repo_id = snap_0.repo_id.clone();

        // 1. 普通 Push：Clone A 新提交推进裸远端 refs/heads/main
        let local_oid_1 = dual.commit_in_a("push_1.txt", b"hello push\n", "feat(a): push commit 1");
        let snap_1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snapshot before normal push");

        let frames_1 = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let frames_1_sink = Arc::clone(&frames_1);
        let push_1 = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-b05-push-normal".to_string(),
                expected_state_version: snap_1.state_version,
            },
            move |frame| {
                frames_1_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect("normal push must succeed");

        let captured_1 = frames_1.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_sync_frame_stream_invariants(&captured_1, "op-b05-push-normal", "completed");
        assert!(!push_1.rejected_non_fast_forward);
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(local_oid_1.as_str())
        );

        // 2. 无上游分支 Publish + set_upstream
        let mut checkout_new = dual.git_command(
            CloneSide::CloneA,
            &["checkout", "-b", "feat/publish-no-upstream"],
        );
        assert!(checkout_new
            .status()
            .expect("checkout new branch")
            .success());
        let publish_oid = dual.commit_in_a(
            "publish_branch.txt",
            b"brand new branch\n",
            "feat(a): branch without upstream",
        );
        let snap_pub = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snapshot before publish");

        // 2a. publish=true + NonInteractive 必须被冻结校验器拒绝
        let bad_pub_err = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b05-publish-bad-mode".to_string(),
                expected_state_version: snap_pub.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("publish=true with NonInteractive must be rejected");
        assert_eq!(bad_pub_err.code, AppErrorCode::InvalidInput);

        // 2b. publish=true + ForegroundInteractive 自动解析当前分支与默认远端并建立上游追踪
        let pub_resp = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-b05-publish-ok".to_string(),
                expected_state_version: snap_pub.state_version,
            },
            |_| {},
        )
        .await
        .expect("publish branch with ForegroundInteractive must succeed");

        assert!(!pub_resp.rejected_non_fast_forward);
        assert_eq!(
            dual.remote()
                .ref_oid("refs/heads/feat/publish-no-upstream")
                .as_deref(),
            Some(publish_oid.as_str())
        );
        let published_branch = pub_resp
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "feat/publish-no-upstream")
            .expect("published local branch must appear in refs");
        assert_eq!(
            published_branch.upstream_full_name.as_deref(),
            Some("refs/remotes/origin/feat/publish-no-upstream"),
            "publish + set_upstream must establish upstream tracking ref"
        );

        // 3. 非快进拒推（严禁自动升级 --force / --force-with-lease，远端 OID 保持不变）
        let mut back_to_main = dual.git_command(CloneSide::CloneA, &["checkout", "main"]);
        assert!(back_to_main.status().expect("checkout main").success());
        dual.fetch_b();
        let mut sync_b = dual.git_command(CloneSide::CloneB, &["reset", "--hard", "origin/main"]);
        assert!(sync_b.status().expect("sync clone_b").success());

        let remote_winning_oid = dual.commit_in_b(
            "remote_wins.txt",
            b"remote diverged commit\n",
            "feat(b): remote ahead commit",
        );
        dual.push_b().expect("push remote diverged commit");

        let _local_diverged_oid = dual.commit_in_a(
            "local_diverged.txt",
            b"local diverged commit\n",
            "feat(a): local diverged commit",
        );
        let snap_nff = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snapshot before non-fast-forward push");

        let nff_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let nff_sink = Arc::clone(&nff_frames);
        let nff_resp = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-b05-push-nff".to_string(),
                expected_state_version: snap_nff.state_version,
            },
            move |frame| {
                nff_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect("non-fast-forward rejection must return structured SyncOperationResponse");

        let captured_nff = nff_frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_sync_frame_stream_invariants(&captured_nff, "op-b05-push-nff", "completed");
        assert!(
            nff_resp.rejected_non_fast_forward,
            "non-fast-forward push must set rejected_non_fast_forward=true"
        );
        assert!(
            !nff_resp.diagnostic_output.trim().is_empty(),
            "non-fast-forward response must include diagnostic_output"
        );
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(remote_winning_oid.as_str()),
            "remote OID must remain unchanged; push must NEVER auto-upgrade to --force"
        );

        // 4. 遵循本地 pre-push Hook（不篡改用户 hooks 配置、不附加 --no-verify）
        let mut checkout_pub =
            dual.git_command(CloneSide::CloneA, &["checkout", "feat/publish-no-upstream"]);
        assert!(checkout_pub
            .status()
            .expect("checkout feat/publish-no-upstream for hook test")
            .success());
        let _hook_commit_oid = dual.commit_in_a(
            "hook_trigger.txt",
            b"commit to trigger pre-push hook\n",
            "feat(a): commit for pre-push hook check",
        );

        let hook_path = dual
            .clone_a_path()
            .join(".git")
            .join("hooks")
            .join("pre-push");
        fs::write(
            &hook_path,
            b"#!/bin/sh\necho \"pre-push hook rejected: policy blocked push\" >&2\nexit 1\n",
        )
        .expect("write local pre-push hook");
        set_executable_permissions(&hook_path).expect("chmod +x pre-push hook");

        let snap_before_hook = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snapshot before pre-push hook test");
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("get handle for hook test");
        let extra_envs = build_isolated_extra_envs(env_guard.path(), None);
        let hook_err = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("feat/publish-no-upstream".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-b05-push-hook-reject".to_string(),
                expected_state_version: snap_before_hook.state_version,
            },
            |_| {},
            &extra_envs,
            None,
        )
        .await
        .expect_err("local pre-push hook rejection must fail push");
        assert_eq!(hook_err.code, AppErrorCode::HookFailed);
        assert!(
            hook_err
                .message
                .to_ascii_lowercase()
                .contains("policy blocked push")
                || hook_err
                    .details
                    .as_ref()
                    .map(|v| v.to_string().to_ascii_lowercase())
                    .is_some_and(|d| d.contains("policy blocked push")),
            "pre-push hook diagnostic must be preserved: {hook_err:?}"
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// 测试用例 4（b06）：前台交互认证替身（allow / deny / wait+cancel / R1-P2-08 静默等待与拒清理后代零孤儿）与 NonInteractive 阻断
// ============================================================================

#[test]
fn test_b06_foreground_askpass_allow_deny_cancel_and_noninteractive_blocking() {
    let _serial = WAVE_11B_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedSyncAppDataFixture::new("b06-auth");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        const AUTH_USER: &str = "turret-auth-user";
        const AUTH_PASS: &str = "turret-secret-pass-987654";

        let bare = BareRemoteFixture::new("b06-auth");
        let isolated_cfg = IsolatedGitConfigFixture::new("b06-auth-cfg");
        let global_cfg_before = isolated_cfg.global_config_bytes();

        let work_guard = ExclusiveTempDir::new_or_panic("turret-wave11b-auth-work");
        let seed_dir = work_guard.path().join("seed");
        let client_dir = work_guard.path().join("client");
        fs::create_dir_all(&seed_dir).expect("create seed dir");

        // 初始化种子仓库并推送初始提交到裸仓
        run_isolated_git(&seed_dir, work_guard.path(), &["init", "-b", "main"]);
        run_isolated_git(
            &seed_dir,
            work_guard.path(),
            &["config", "--local", "user.name", "Seed User"],
        );
        run_isolated_git(
            &seed_dir,
            work_guard.path(),
            &["config", "--local", "user.email", "seed@turret.local"],
        );
        run_isolated_git(
            &seed_dir,
            work_guard.path(),
            &["config", "--local", "commit.gpgsign", "false"],
        );
        fs::write(seed_dir.join("seed.txt"), b"v1\n").expect("write seed v1");
        run_isolated_git(&seed_dir, work_guard.path(), &["add", "seed.txt"]);
        run_isolated_git(&seed_dir, work_guard.path(), &["commit", "-m", "init v1"]);
        let seed_v1_obj = run_isolated_git(&seed_dir, work_guard.path(), &["cat-file", "-p", "HEAD"]);
        assert!(
            seed_v1_obj.contains("1700000000 +0000"),
            "RES-R1-P2-01: seed commit v1 must use deterministic fixed timestamp: {seed_v1_obj}"
        );
        let bare_url = bare.file_url();
        run_isolated_git(
            &seed_dir,
            work_guard.path(),
            &["remote", "add", "origin", &bare_url],
        );
        run_isolated_git(
            &seed_dir,
            work_guard.path(),
            &["push", "-u", "origin", "main"],
        );

        // 启动本地 Basic-Auth Git Smart HTTP 服务器（包装同一裸仓）
        let http_server = LocalBasicAuthGitHttpServer::start(
            bare.path().to_path_buf(),
            work_guard.path().to_path_buf(),
            AUTH_USER,
            AUTH_PASS,
        );
        let http_url = http_server.repo_url();

        // 从本地 file:// 克隆客户端工作区，再把 origin 改为需要 Basic-Auth 的本地 HTTP URL，并清空 credential.helper
        let client_str = strip_windows_verbatim_prefix(&client_dir)
            .to_string_lossy()
            .into_owned();
        run_isolated_git(
            work_guard.path(),
            work_guard.path(),
            &["clone", &bare_url, &client_str],
        );
        run_isolated_git(
            &client_dir,
            work_guard.path(),
            &["remote", "set-url", "origin", &http_url],
        );
        // 清空本地 credential.helper 防止宿主系统钥匙串介入，确保 100% 经 GIT_ASKPASS 路径
        run_isolated_git(
            &client_dir,
            work_guard.path(),
            &["config", "--local", "credential.helper", ""],
        );

        // 远端推进一笔新提交待 Fetch
        fs::write(seed_dir.join("seed.txt"), b"v2-remote\n").expect("write seed v2");
        run_isolated_git(&seed_dir, work_guard.path(), &["add", "seed.txt"]);
        run_isolated_git(
            &seed_dir,
            work_guard.path(),
            &["commit", "-m", "feat: remote v2"],
        );
        let seed_v2_obj = run_isolated_git(&seed_dir, work_guard.path(), &["cat-file", "-p", "HEAD"]);
        assert!(
            seed_v2_obj.contains("1700000000 +0000"),
            "RES-R1-P2-01: seed commit v2 must use deterministic fixed timestamp: {seed_v2_obj}"
        );
        run_isolated_git(&seed_dir, work_guard.path(), &["push", "origin", "main"]);
        let expected_v2_oid = bare
            .ref_oid("refs/heads/main")
            .expect("bare main v2 OID must exist");

        let state = app_data_fixture.new_isolated_app_state();
        let snap_0 = commands::repo_open_in_state(
            &state,
            client_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open http client repo");
        let repo_id = snap_0.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("get handle for auth tests");

        // --- 1. NonInteractive 模式即使注入可用 GIT_ASKPASS 也必须阻断交互认证 ---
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
            let frames_sink = Arc::clone(&frames);
            let err = fetch_remote_with_env(
                &handle,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-b06-noninteractive-block".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                move |frame| {
                    frames_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(frame);
                },
                &envs,
                None,
            )
            .await
            .expect_err("NonInteractive mode must block HTTP auth prompts");

            assert_eq!(err.code, AppErrorCode::AuthFailed);
            assert!(
                !allow_double.was_invoked(),
                "NonInteractive mode must NEVER invoke GIT_ASKPASS"
            );
            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, "op-b06-noninteractive-block", "failed");
            assert!(
                !captured
                    .iter()
                    .any(|f| matches!(f, SyncStreamFrame::AuthWaiting { .. })),
                "NonInteractive mode must never emit AuthWaiting frame"
            );
        }

        // --- 2. ForegroundInteractive + Deny 替身：失败返回 AuthFailed 且带诊断输出 ---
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
            let frames_sink = Arc::clone(&frames);
            let err = fetch_remote_with_env(
                &handle,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b06-askpass-deny".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                move |frame| {
                    frames_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(frame);
                },
                &envs,
                None,
            )
            .await
            .expect_err("askpass deny must fail fetch");

            assert!(deny_double.was_invoked(), "GIT_ASKPASS must be invoked");
            assert_eq!(err.code, AppErrorCode::AuthFailed);
            assert!(!err.message.trim().is_empty());
            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, "op-b06-askpass-deny", "failed");
            assert!(
                captured
                    .iter()
                    .any(|f| matches!(f, SyncStreamFrame::AuthWaiting { .. })),
                "ForegroundInteractive must emit AuthWaiting when askpass prompts"
            );
        }

        // --- 2b. R1-P2-08 静默拒绝（不输出任何识别器提示文本）仍须精确归类为 AuthFailed ---
        {
            let silent_deny_double =
                AskpassTestDouble::create(AskpassMode::SilentDeny, AUTH_USER, AUTH_PASS);
            let mut envs = build_isolated_extra_envs(
                work_guard.path(),
                Some(isolated_cfg.global_config_path()),
            );
            envs.push((
                OsString::from("GIT_ASKPASS"),
                silent_deny_double.wrapper_os_string(),
            ));

            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let frames_sink = Arc::clone(&frames);
            let err = fetch_remote_with_env(
                &handle,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b06-askpass-silent-deny".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                move |frame| {
                    frames_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(frame);
                },
                &envs,
                None,
            )
            .await
            .expect_err("silent askpass deny must fail fetch");

            assert!(
                silent_deny_double.was_invoked(),
                "silent deny GIT_ASKPASS must be invoked"
            );
            assert_eq!(err.code, AppErrorCode::AuthFailed);
            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, "op-b06-askpass-silent-deny", "failed");
        }

        // --- 3. ForegroundInteractive + Wait 替身：认证等待中调用 cancel_sync 整树终结无孤儿进程 ---
        {
            let wait_double =
                AskpassTestDouble::create(AskpassMode::WaitUntilKilled, AUTH_USER, AUTH_PASS);
            let mut envs = build_isolated_extra_envs(
                work_guard.path(),
                Some(isolated_cfg.global_config_path()),
            );
            envs.push((
                OsString::from("GIT_ASKPASS"),
                wait_double.wrapper_os_string(),
            ));

            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let frames_sink = Arc::clone(&frames);
            let auth_waiting_seen = Arc::new(AtomicBool::new(false));
            let auth_waiting_flag = Arc::clone(&auth_waiting_seen);

            let op_id = "op-b06-askpass-wait-cancel".to_string();
            let handle_for_task = Arc::clone(&handle);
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
                    &handle_for_task,
                    req,
                    move |frame| {
                        if matches!(frame, SyncStreamFrame::AuthWaiting { .. }) {
                            auth_waiting_flag.store(true, Ordering::SeqCst);
                        }
                        frames_sink
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(frame);
                    },
                    &envs,
                    None,
                )
                .await
            });

            // 等待 askpass 写出 PID 标记并发出 AuthWaiting 帧（上限 8 秒）
            let wait_deadline = Instant::now() + Duration::from_secs(8);
            let mut pid_marker: Option<AskpassPidMarker> = None;
            while Instant::now() < wait_deadline {
                if pid_marker.is_none() {
                    pid_marker = wait_double.read_pid_marker();
                }
                if pid_marker.is_some() && auth_waiting_seen.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let marker = pid_marker
                .expect("wait-mode GIT_ASKPASS must write wrapper/child PIDs before cancel");
            assert!(
                auth_waiting_seen.load(Ordering::SeqCst),
                "must observe AuthWaiting frame before cancelling"
            );

            let cancelled_active = cancel_sync(&op_id)
                .await
                .expect("cancel_sync must succeed on active wait operation");
            assert!(
                cancelled_active,
                "cancel_sync must accept active sync operation"
            );

            let task_err = fetch_task
                .await
                .expect("join cancelled fetch task")
                .expect_err("cancelled fetch must return Err(Cancelled)");
            assert_eq!(task_err.code, AppErrorCode::Cancelled);

            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, &op_id, "cancelled");

            // 确认 askpass 进程与其派生的休眠子进程全部彻底退出，零孤儿残留
            let reap_deadline = Instant::now() + Duration::from_secs(2);
            while (is_process_alive(marker.wrapper_pid) || is_process_alive(marker.child_pid))
                && Instant::now() < reap_deadline
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                !is_process_alive(marker.wrapper_pid),
                "askpass wrapper PID {} must be dead after cancel_sync",
                marker.wrapper_pid
            );
            assert!(
                !is_process_alive(marker.child_pid),
                "askpass child PID {} must be dead after cancel_sync",
                marker.child_pid
            );
        }

        // --- 3b. R1-P2-08 去自证 Fetch 取消：静默等待（零等待文本）+ 忽略 SIGTERM/SIGINT + 拒绝自行清理子/孙进程 ---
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
            let frames_sink = Arc::clone(&frames);
            let op_id = "op-b06-askpass-silent-uncoop-fetch-cancel".to_string();
            let handle_for_task = Arc::clone(&handle);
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
                    &handle_for_task,
                    req,
                    move |frame| {
                        frames_sink
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(frame);
                    },
                    &envs,
                    None,
                )
                .await
            });

            // 仅等待子进程写出含三层 PID（wrapper/child/grandchild）的标记文件，严禁依赖替身自报等待文本
            let wait_deadline = Instant::now() + Duration::from_secs(8);
            let mut pid_marker: Option<AskpassPidMarker> = None;
            while Instant::now() < wait_deadline {
                if let Some(m) = uncoop_double.read_pid_marker() {
                    if m.grandchild_pid.is_some() {
                        pid_marker = Some(m);
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let marker = pid_marker.expect(
                "silent uncooperative GIT_ASKPASS must spawn wrapper/child/grandchild before cancel",
            );
            let grandchild_pid = marker
                .grandchild_pid
                .expect("grandchild PID must be recorded");
            assert!(uncoop_double.was_invoked());
            assert!(
                is_process_alive(marker.wrapper_pid)
                    && is_process_alive(marker.child_pid)
                    && is_process_alive(grandchild_pid),
                "all 3 uncooperative askpass processes must be alive before cancel_sync"
            );

            let cancelled_active = cancel_sync(&op_id)
                .await
                .expect("cancel_sync must accept active silent uncooperative fetch");
            assert!(cancelled_active);

            let task_err = fetch_task
                .await
                .expect("join cancelled silent uncooperative fetch")
                .expect_err("cancelled silent uncooperative fetch must return Err(Cancelled)");
            assert_eq!(task_err.code, AppErrorCode::Cancelled);

            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, &op_id, "cancelled");

            // 后端进程树回收必须在无替身配合的情况下可靠终止 wrapper、child 与 grandchild 全部三层进程
            let reap_deadline = Instant::now() + Duration::from_millis(2_500);
            while (is_process_alive(marker.wrapper_pid)
                || is_process_alive(marker.child_pid)
                || is_process_alive(grandchild_pid))
                && Instant::now() < reap_deadline
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                !is_process_alive(marker.wrapper_pid),
                "uncooperative askpass wrapper PID {} must be killed by backend tree terminator",
                marker.wrapper_pid
            );
            assert!(
                !is_process_alive(marker.child_pid),
                "uncooperative askpass child PID {} must be killed by backend tree terminator",
                marker.child_pid
            );
            assert!(
                !is_process_alive(grandchild_pid),
                "uncooperative askpass grandchild PID {} must be killed by backend tree terminator",
                grandchild_pid
            );
        }

        // --- 3c. R1-P2-08 去自证 Push 认证取消：静默 + 拒清理后代三层进程在 Push 取消时全部终结且远端不建分支 ---
        {
            run_isolated_git(
                &client_dir,
                work_guard.path(),
                &["config", "--local", "user.name", "Client Auth Test"],
            );
            run_isolated_git(
                &client_dir,
                work_guard.path(),
                &["config", "--local", "user.email", "client@turret.local"],
            );
            run_isolated_git(
                &client_dir,
                work_guard.path(),
                &["config", "--local", "commit.gpgsign", "false"],
            );
            run_isolated_git(
                &client_dir,
                work_guard.path(),
                &["checkout", "-b", "feat/auth-push-cancel"],
            );
            fs::write(client_dir.join("push_cancel.txt"), b"pending push auth\n")
                .expect("write push_cancel.txt");
            run_isolated_git(&client_dir, work_guard.path(), &["add", "push_cancel.txt"]);
            run_isolated_git(
                &client_dir,
                work_guard.path(),
                &["commit", "-m", "feat: unpushed branch for auth cancel"],
            );
            let snap_before_push_cancel =
                commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                    .await
                    .expect("refresh snapshot before push auth cancel");

            let push_uncoop = AskpassTestDouble::create(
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
                push_uncoop.wrapper_os_string(),
            ));

            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let frames_sink = Arc::clone(&frames);
            let op_id = "op-b06-askpass-silent-uncoop-push-cancel".to_string();
            let handle_for_task = Arc::clone(&handle);
            let req = PushRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("feat/auth-push-cancel".to_string()),
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: op_id.clone(),
                expected_state_version: snap_before_push_cancel.state_version,
            };

            let push_task = tokio::spawn(async move {
                push_remote_with_env(
                    &handle_for_task,
                    req,
                    move |frame| {
                        frames_sink
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(frame);
                    },
                    &envs,
                    None,
                )
                .await
            });

            let wait_deadline = Instant::now() + Duration::from_secs(8);
            let mut pid_marker: Option<AskpassPidMarker> = None;
            while Instant::now() < wait_deadline {
                if let Some(m) = push_uncoop.read_pid_marker() {
                    if m.grandchild_pid.is_some() {
                        pid_marker = Some(m);
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let marker = pid_marker.expect(
                "silent uncooperative push GIT_ASKPASS must spawn wrapper/child/grandchild",
            );
            let grandchild_pid = marker
                .grandchild_pid
                .expect("push grandchild PID must be recorded");
            assert!(
                is_process_alive(marker.wrapper_pid)
                    && is_process_alive(marker.child_pid)
                    && is_process_alive(grandchild_pid),
                "all 3 push askpass processes must be alive before cancel_sync"
            );

            assert!(cancel_sync(&op_id)
                .await
                .expect("cancel_sync must accept active silent uncooperative push"));
            let task_err = push_task
                .await
                .expect("join cancelled silent uncooperative push")
                .expect_err("cancelled silent uncooperative push must return Err(Cancelled)");
            assert_eq!(task_err.code, AppErrorCode::Cancelled);

            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, &op_id, "cancelled");

            let reap_deadline = Instant::now() + Duration::from_millis(2_500);
            while (is_process_alive(marker.wrapper_pid)
                || is_process_alive(marker.child_pid)
                || is_process_alive(grandchild_pid))
                && Instant::now() < reap_deadline
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!is_process_alive(marker.wrapper_pid));
            assert!(!is_process_alive(marker.child_pid));
            assert!(!is_process_alive(grandchild_pid));
            assert!(
                bare.ref_oid("refs/heads/feat/auth-push-cancel").is_none(),
                "cancelled push must never create remote branch"
            );

            // 切回 main 并刷新快照，继续后续 Allow / SilentAllow 测试
            run_isolated_git(&client_dir, work_guard.path(), &["checkout", "main"]);
            let _ = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh snapshot after returning to main");
        }

        // --- 4. ForegroundInteractive + Allow 替身：成功通过认证、更新远端跟踪引用且诊断零密码泄漏 ---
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
            let frames_sink = Arc::clone(&frames);
            let resp = fetch_remote_with_env(
                &handle,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b06-askpass-allow".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                move |frame| {
                    frames_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(frame);
                },
                &envs,
                None,
            )
            .await
            .expect("ForegroundInteractive fetch with allow GIT_ASKPASS must succeed");

            assert!(
                allow_double.was_invoked(),
                "allow GIT_ASKPASS must be invoked"
            );
            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(&captured, "op-b06-askpass-allow", "completed");
            assert!(
                captured
                    .iter()
                    .any(|f| matches!(f, SyncStreamFrame::AuthWaiting { .. })),
                "ForegroundInteractive allow flow must emit AuthWaiting"
            );
            assert!(
                !resp.diagnostic_output.contains(AUTH_PASS),
                "diagnostic_output must never leak plaintext password"
            );
            for frame in &captured {
                let json = serde_json::to_string(frame).expect("serialize frame");
                assert!(
                    !json.contains(AUTH_PASS),
                    "SyncStreamFrame must never leak plaintext password"
                );
            }

            let origin_main = resp
                .refs
                .remote_branches
                .iter()
                .find(|r| r.short_name == "origin/main")
                .expect("origin/main must exist after authenticated fetch");
            assert_eq!(origin_main.target_oid, expected_v2_oid);
        }

        // --- 4b. R1-P2-08 静默允许（零 stderr 等待文本）仍须成功完成认证拉取且零密码泄漏 ---
        {
            fs::write(seed_dir.join("seed.txt"), b"v3-silent-allow\n").expect("write seed v3");
            run_isolated_git(&seed_dir, work_guard.path(), &["add", "seed.txt"]);
            run_isolated_git(
                &seed_dir,
                work_guard.path(),
                &["commit", "-m", "feat: remote v3 for silent allow"],
            );
            run_isolated_git(&seed_dir, work_guard.path(), &["push", "origin", "main"]);
            let expected_v3_oid = bare
                .ref_oid("refs/heads/main")
                .expect("bare main v3 OID must exist");
            assert_ne!(expected_v3_oid, expected_v2_oid);

            let silent_allow_double =
                AskpassTestDouble::create(AskpassMode::SilentAllow, AUTH_USER, AUTH_PASS);
            let mut envs = build_isolated_extra_envs(
                work_guard.path(),
                Some(isolated_cfg.global_config_path()),
            );
            envs.push((
                OsString::from("GIT_ASKPASS"),
                silent_allow_double.wrapper_os_string(),
            ));

            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let frames_sink = Arc::clone(&frames);
            let resp = fetch_remote_with_env(
                &handle,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-b06-askpass-silent-allow".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                move |frame| {
                    frames_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(frame);
                },
                &envs,
                None,
            )
            .await
            .expect("ForegroundInteractive fetch with silent allow GIT_ASKPASS must succeed");

            assert!(silent_allow_double.was_invoked());
            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_frame_stream_invariants(
                &captured,
                "op-b06-askpass-silent-allow",
                "completed",
            );
            assert!(
                !resp.diagnostic_output.contains(AUTH_PASS),
                "silent allow diagnostic_output must never leak plaintext password"
            );
            for frame in &captured {
                let json = serde_json::to_string(frame).expect("serialize frame");
                assert!(
                    !json.contains(AUTH_PASS),
                    "silent allow SyncStreamFrame must never leak plaintext password"
                );
            }
            let origin_main = resp
                .refs
                .remote_branches
                .iter()
                .find(|r| r.short_name == "origin/main")
                .expect("origin/main must exist after silent authenticated fetch");
            assert_eq!(origin_main.target_oid, expected_v3_oid);
        }

        // 核验隔离 global gitconfig 未被同步操作污染
        assert_eq!(
            isolated_cfg.global_config_bytes(),
            global_cfg_before,
            "isolated global gitconfig must remain untouched by sync auth policies"
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// 测试用例 5（b06）：单仓写队列串行化、过期 expected_state_version 拒绝、跨接口取消联动与 R1-P2-08 真实增量大对象慢传输
// ============================================================================

#[test]
fn test_b06_write_queue_serialization_stale_state_version_and_cancel_bridge() {
    let _serial = WAVE_11B_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedSyncAppDataFixture::new("b06-queue");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        let dual = DualCloneFixture::new("b06-queue");
        let slow = SlowTransportFixture::new("b06-queue-slow");
        let state = app_data_fixture.new_isolated_app_state();

        let snap_0 = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open clone_a for queue test");
        let repo_id = snap_0.repo_id.clone();

        // 先推送一笔远端提交并推进本地 state_version（令旧版本 snap_0.state_version 必然过期）
        let _b_oid = dual.commit_in_b("queue_b.txt", b"remote queue\n", "feat(b): queue commit");
        dual.push_b().expect("push clone_b queue commit");

        let fetch_ok = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b06-advance-ver".to_string(),
                expected_state_version: snap_0.state_version,
            },
            |_| {},
        )
        .await
        .expect("initial fetch to advance state_version");
        assert!(fetch_ok.snapshot.state_version > snap_0.state_version);

        // 1. 过期 expected_state_version 对 fetch / pull / push 均返回 StaleState 且附带最新版本号和 Failed 终态帧
        let stale_ver = snap_0.state_version;
        let latest_ver = fetch_ok.snapshot.state_version;

        let stale_fetch_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let sf_sink = Arc::clone(&stale_fetch_frames);
        let stale_fetch_err = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b06-stale-fetch".to_string(),
                expected_state_version: stale_ver,
            },
            move |frame| {
                sf_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect_err("stale expected_state_version must be rejected by repo_fetch");
        assert_eq!(stale_fetch_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_fetch_err.latest_state_version, Some(latest_ver));
        let sf_captured = stale_fetch_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_sync_frame_stream_invariants(&sf_captured, "op-b06-stale-fetch", "failed");

        let stale_pull_err = commands::repo_pull_with_sink_in_state(
            &state,
            PullRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b06-stale-pull".to_string(),
                expected_state_version: stale_ver,
            },
            |_| {},
        )
        .await
        .expect_err("stale expected_state_version must be rejected by repo_pull");
        assert_eq!(stale_pull_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_pull_err.latest_state_version, Some(latest_ver));

        let stale_push_err = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b06-stale-push".to_string(),
                expected_state_version: stale_ver,
            },
            |_| {},
        )
        .await
        .expect_err("stale expected_state_version must be rejected by repo_push");
        assert_eq!(stale_push_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_push_err.latest_state_version, Some(latest_ver));

        // 2. 单仓写队列串行化验证：两条并发同步请求携带相同当前版本时，队列严格串行执行，先入队者成功推进版本、后入队者收到 StaleState（绝不产生 ExternalLock 或并行冲突）
        let state_arc = Arc::new(state);
        let s1 = Arc::clone(&state_arc);
        let s2 = Arc::clone(&state_arc);
        let r1 = repo_id.clone();
        let r2 = repo_id.clone();

        let task_a = tokio::spawn(async move {
            commands::repo_fetch_with_sink_in_state(
                &s1,
                FetchRequest {
                    repo_id: r1,
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-b06-serial-a".to_string(),
                    expected_state_version: latest_ver,
                },
                |_| {},
            )
            .await
        });
        let task_b = tokio::spawn(async move {
            commands::repo_fetch_with_sink_in_state(
                &s2,
                FetchRequest {
                    repo_id: r2,
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-b06-serial-b".to_string(),
                    expected_state_version: latest_ver,
                },
                |_| {},
            )
            .await
        });

        let res_a = task_a.await.expect("join serial task_a");
        let res_b = task_b.await.expect("join serial task_b");
        let (winner, loser_err) = match (res_a, res_b) {
            (Ok(ok), Err(err)) | (Err(err), Ok(ok)) => (ok, err),
            (Ok(a), Ok(b)) => panic!(
                "concurrent same-version sync writes must serialize with exactly one StaleState, got two Ok: v1={}, v2={}",
                a.snapshot.state_version, b.snapshot.state_version
            ),
            (Err(e1), Err(e2)) => panic!(
                "concurrent same-version sync writes must have one winner, got two Err: {e1:?}, {e2:?}"
            ),
        };
        assert_eq!(
            loser_err.code,
            AppErrorCode::StaleState,
            "second queued write must fail cleanly with StaleState instead of ExternalLock"
        );
        assert_eq!(
            loser_err.latest_state_version,
            Some(winner.snapshot.state_version)
        );

        // 3. 提前取消通过 `cancel_repo_operation` 联动取消随后的 `repo_fetch`（验证 lib.rs <-> cli_writer 取消桥接）
        let pre_cancel_op = "op-b06-pre-cancel-bridge";
        let pre_status = cancel_repo_operation(pre_cancel_op, Some(&repo_id))
            .expect("record pre-cancel via cancel_repo_operation");
        assert_eq!(pre_status, OperationCancelStatus::RecordedPreCancel);

        let pre_cancel_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let pc_sink = Arc::clone(&pre_cancel_frames);
        let pre_cancel_err = commands::repo_fetch_with_sink_in_state(
            &state_arc,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: pre_cancel_op.to_string(),
                expected_state_version: winner.snapshot.state_version,
            },
            move |frame| {
                pc_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect_err("pre-cancelled fetch must immediately fail with Cancelled");
        assert_eq!(pre_cancel_err.code, AppErrorCode::Cancelled);
        let pc_captured = pre_cancel_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_sync_frame_stream_invariants(&pc_captured, pre_cancel_op, "cancelled");

        // 4. R1-P2-08 真实增量大对象慢传输：初始 Clone 后向裸仓新增 8 笔不可压缩大对象提交，
        // 核实传输前本地与远端 OID 存在真实差异，再执行限速 Fetch 中途取消（验证进度与零残留进程且跟踪引用未推进）
        // 以及真实增量 Fetch + Pull 完结（验证大对象进度、HEAD 与落盘字节完整一致）
        let slow_client = ExclusiveTempDir::new_or_panic("turret-wave11b-slow-client");
        let slow_repo = slow_client.path().join("work");
        let slow_pusher = slow_client.path().join("pusher");
        let slow_ctrl = slow_client.path().join("slow-ctrl");
        fs::create_dir_all(&slow_ctrl).expect("create slow sync control dir");

        let slow_remote_url = slow.remote_url();
        let initial_remote_oid = slow.remote_head_oid().to_string();
        let slow_repo_str = strip_windows_verbatim_prefix(&slow_repo)
            .to_string_lossy()
            .into_owned();
        run_isolated_git(
            slow_client.path(),
            slow_client.path(),
            &["clone", &slow_remote_url, &slow_repo_str],
        );

        let slow_snap = commands::repo_open_in_state(
            &state_arc,
            slow_repo.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open slow transport client repo");
        let slow_repo_id = slow_snap.repo_id.clone();
        assert_eq!(
            slow_snap.head_oid.as_deref(),
            Some(initial_remote_oid.as_str()),
            "initial clone must start at pre-advance remote HEAD OID"
        );

        // 在完成初始 Clone 后，经独立 pusher 克隆向裸远端新增 8 笔 48 KiB 不可压缩大对象提交（共 ~384 KiB）
        const INCREMENTAL_COMMIT_COUNT: usize = 8;
        const INCREMENTAL_BLOB_BYTES: usize = 48 * 1024;
        let slow_pusher_str = strip_windows_verbatim_prefix(&slow_pusher)
            .to_string_lossy()
            .into_owned();
        run_isolated_git(
            slow_client.path(),
            slow_client.path(),
            &["clone", &slow_remote_url, &slow_pusher_str],
        );
        for (k, v) in [
            ("user.name", "Slow Incremental Pusher"),
            ("user.email", "slow-inc@turret.local"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            run_isolated_git(
                &slow_pusher,
                slow_client.path(),
                &["config", "--local", k, v],
            );
        }

        let inc_dir = slow_pusher.join("incremental");
        fs::create_dir_all(&inc_dir).expect("create incremental blobs dir in pusher");
        let mut rng_state: u64 = 0x5455_5252_4554_11B2;
        let mut next_u64 = || {
            rng_state = rng_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = rng_state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        let mut expected_blob_digests: Vec<(String, String)> =
            Vec::with_capacity(INCREMENTAL_COMMIT_COUNT);
        for idx in 1..=INCREMENTAL_COMMIT_COUNT {
            let mut payload = Vec::with_capacity(INCREMENTAL_BLOB_BYTES);
            while payload.len() < INCREMENTAL_BLOB_BYTES {
                payload.extend_from_slice(&next_u64().to_le_bytes());
            }
            let rel_path = format!("incremental/payload_{idx:02}.bin");
            expected_blob_digests.push((rel_path.clone(), compute_sha256_hex(&payload)));
            fs::write(slow_pusher.join(&rel_path), &payload)
                .expect("write incremental large blob");
            run_isolated_git(&slow_pusher, slow_client.path(), &["add", "--", &rel_path]);
            let msg = format!("feat(slow): incremental large object #{idx}");
            run_isolated_git(&slow_pusher, slow_client.path(), &["commit", "-m", &msg]);
        }
        run_isolated_git(
            &slow_pusher,
            slow_client.path(),
            &["push", "origin", "main"],
        );

        let new_remote_oid = slow
            .remote()
            .ref_oid("refs/heads/main")
            .expect("advanced bare remote main OID must exist");
        assert_ne!(
            new_remote_oid, initial_remote_oid,
            "bare remote OID must advance after pushing new large-object commits"
        );

        // 核实传输前本地 HEAD 与 origin/main 跟踪引用均明显落后于远端最新 OID
        let refs_before_slow = commands::repo_list_refs_in_state(
            &state_arc,
            ListRefsRequest {
                repo_id: slow_repo_id.clone(),
            },
        )
        .await
        .expect("list_refs before incremental slow fetch");
        assert_eq!(
            refs_before_slow.head_oid.as_deref(),
            Some(initial_remote_oid.as_str())
        );
        let origin_main_before = refs_before_slow
            .remote_branches
            .iter()
            .find(|r| r.short_name == "origin/main")
            .expect("origin/main tracking ref before incremental fetch");
        assert_eq!(origin_main_before.target_oid, initial_remote_oid);
        assert_ne!(origin_main_before.target_oid, new_remote_oid);

        // 在客户端本地仓库配置受控限速 `remote.origin.uploadpack`，真实限速大对象传输
        let slow_env_state = EnvFixState::new();
        let python_bin = resolve_python3_for_test(&slow_env_state);
        let git_bin = strip_windows_verbatim_prefix(Path::new(
            &slow_env_state.resolve_git_program(None),
        ))
        .to_string_lossy()
        .into_owned();
        let upload_pack_script = slow_ctrl.join("slow_sync_upload_pack.py");
        let upload_pack_cfg_path = slow_ctrl.join("slow_sync_cfg.json");
        let cancel_started_marker = slow_ctrl.join("started_cancel.marker");
        fs::write(&upload_pack_script, SLOW_SYNC_UPLOAD_PACK_PY.as_bytes())
            .expect("write slow_sync_upload_pack.py");
        fs::write(
            &upload_pack_cfg_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "gitBin": git_bin.as_str(),
                "startedMarkerPath": strip_windows_verbatim_prefix(&cancel_started_marker)
                    .to_string_lossy()
                    .into_owned(),
                "chunkSize": 1024,
                "delayMs": 35
            }))
            .expect("serialize slow_sync_cfg.json for cancel"),
        )
        .expect("write slow_sync_cfg.json for cancel");

        let canonical_script =
            fs::canonicalize(&upload_pack_script).unwrap_or_else(|_| upload_pack_script.clone());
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
        let upload_pack_cmd = format!(
            "{} {}",
            sh_single_quote_token(&python_git_path),
            sh_single_quote_token(&script_git_path)
        );
        run_isolated_git(
            &slow_repo,
            slow_client.path(),
            &["config", "--local", "remote.origin.uploadpack", &upload_pack_cmd],
        );

        let slow_handle = state_arc
            .repo_manager
            .get_handle(&slow_repo_id)
            .expect("get slow repo handle");
        let slow_envs = build_isolated_extra_envs(slow_client.path(), None);

        // 4a. 限速增量 Fetch：观测到真实 upload-pack 启动标记与真实传输进度帧后中途取消，验证零孤儿且跟踪引用未推进
        let cancel_fetch_op = "op-b06-slow-incremental-fetch-cancel".to_string();
        let cancel_fetch_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let cf_sink = Arc::clone(&cancel_fetch_frames);
        let saw_real_transfer_progress = Arc::new(AtomicBool::new(false));
        let saw_progress_cb = Arc::clone(&saw_real_transfer_progress);
        let handle_for_cancel_fetch = Arc::clone(&slow_handle);
        let envs_for_cancel_fetch = slow_envs.clone();
        let req_for_cancel_fetch = FetchRequest {
            repo_id: slow_repo_id.clone(),
            remote_name: Some("origin".to_string()),
            prune: false,
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: cancel_fetch_op.clone(),
            expected_state_version: slow_snap.state_version,
        };

        let slow_fetch_cancel_task = tokio::spawn(async move {
            fetch_remote_with_env(
                &handle_for_cancel_fetch,
                req_for_cancel_fetch,
                move |frame| {
                    if let SyncStreamFrame::Progress { ref phase, .. } = frame {
                        if matches!(
                            phase.as_str(),
                            "Enumerating"
                                | "Counting"
                                | "Compressing"
                                | "Receiving"
                                | "Resolving"
                                | "Unpacking"
                        ) {
                            saw_progress_cb.store(true, Ordering::SeqCst);
                        }
                    }
                    cf_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(frame);
                },
                &envs_for_cancel_fetch,
                None,
            )
            .await
        });

        let wait_deadline = Instant::now() + Duration::from_secs(12);
        let mut slow_marker: Option<SlowUploadPackPidMarker> = None;
        while Instant::now() < wait_deadline {
            if slow_marker.is_none() {
                if let Ok(bytes) = fs::read(&cancel_started_marker) {
                    slow_marker = serde_json::from_slice::<SlowUploadPackPidMarker>(&bytes).ok();
                }
            }
            if slow_marker.is_some() && saw_real_transfer_progress.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let started_marker =
            slow_marker.expect("throttled incremental fetch must launch slow_sync_upload_pack.py");
        assert!(
            saw_real_transfer_progress.load(Ordering::SeqCst),
            "must observe real Git transfer progress frames from incremental large-object fetch before cancel"
        );

        assert!(
            cancel_sync(&cancel_fetch_op)
                .await
                .expect("cancel_sync must accept active incremental fetch"),
            "cancel_sync must return true for active throttled fetch"
        );
        let cancel_fetch_err = slow_fetch_cancel_task
            .await
            .expect("join cancelled incremental fetch")
            .expect_err("cancelled incremental fetch must return Err(Cancelled)");
        assert_eq!(cancel_fetch_err.code, AppErrorCode::Cancelled);

        let captured_cancel_frames = cancel_fetch_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_sync_frame_stream_invariants(&captured_cancel_frames, &cancel_fetch_op, "cancelled");
        assert!(
            captured_cancel_frames.iter().any(|f| matches!(
                f,
                SyncStreamFrame::Progress { phase, .. }
                    if matches!(
                        phase.as_str(),
                        "Enumerating"
                            | "Counting"
                            | "Compressing"
                            | "Receiving"
                            | "Resolving"
                            | "Unpacking"
                    )
            )),
            "cancelled incremental fetch stream must retain real Git transfer Progress frames"
        );

        let reap_deadline = Instant::now() + Duration::from_millis(2_500);
        while (is_process_alive(started_marker.wrapper_pid)
            || is_process_alive(started_marker.upload_pack_pid))
            && Instant::now() < reap_deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !is_process_alive(started_marker.wrapper_pid),
            "slow upload-pack wrapper PID {} must exit after cancel",
            started_marker.wrapper_pid
        );
        assert!(
            !is_process_alive(started_marker.upload_pack_pid),
            "git upload-pack PID {} must exit after cancel",
            started_marker.upload_pack_pid
        );

        // 核实中途取消的 Fetch 未推进 origin/main 跟踪引用
        let refs_after_cancel = commands::repo_list_refs_in_state(
            &state_arc,
            ListRefsRequest {
                repo_id: slow_repo_id.clone(),
            },
        )
        .await
        .expect("list_refs after cancelled incremental fetch");
        let origin_main_after_cancel = refs_after_cancel
            .remote_branches
            .iter()
            .find(|r| r.short_name == "origin/main")
            .expect("origin/main after cancelled incremental fetch");
        assert_eq!(
            origin_main_after_cancel.target_oid, initial_remote_oid,
            "cancelled incremental fetch must leave origin/main unchanged"
        );

        // 4b. 放开限速完成真实增量 Fetch 与 Pull，验证真实进度帧、ahead/behind、HEAD 推进与全部大对象字节落盘
        let complete_started_marker = slow_ctrl.join("started_complete.marker");
        fs::write(
            &upload_pack_cfg_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "gitBin": git_bin.as_str(),
                "startedMarkerPath": strip_windows_verbatim_prefix(&complete_started_marker)
                    .to_string_lossy()
                    .into_owned(),
                "chunkSize": 65_536,
                "delayMs": 1
            }))
            .expect("serialize slow_sync_cfg.json for complete"),
        )
        .expect("write slow_sync_cfg.json for complete");

        let slow_snap_after_cancel =
            commands::repo_get_snapshot_in_state(&state_arc, slow_repo_id.clone())
                .await
                .expect("refresh slow repo snapshot after cancel");

        let complete_fetch_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let cff_sink = Arc::clone(&complete_fetch_frames);
        let slow_fetch = fetch_remote_with_env(
            &slow_handle,
            FetchRequest {
                repo_id: slow_repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b06-slow-incremental-fetch-ok".to_string(),
                expected_state_version: slow_snap_after_cancel.state_version,
            },
            move |frame| {
                cff_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
            &slow_envs,
            None,
        )
        .await
        .expect("incremental large-object fetch must succeed");
        assert!(
            complete_started_marker.exists(),
            "complete incremental fetch must actually invoke upload-pack"
        );
        let captured_complete_fetch = complete_fetch_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_sync_frame_stream_invariants(
            &captured_complete_fetch,
            "op-b06-slow-incremental-fetch-ok",
            "completed",
        );
        assert!(
            captured_complete_fetch.iter().any(|f| matches!(
                f,
                SyncStreamFrame::Progress { phase, .. }
                    if matches!(
                        phase.as_str(),
                        "Enumerating"
                            | "Counting"
                            | "Compressing"
                            | "Receiving"
                            | "Resolving"
                            | "Unpacking"
                    )
            )),
            "completed incremental fetch must emit real Git transfer Progress frames"
        );
        assert_eq!(
            slow_fetch.snapshot.head_oid.as_deref(),
            Some(initial_remote_oid.as_str()),
            "incremental fetch must not advance local HEAD"
        );
        let fetched_origin_main = slow_fetch
            .refs
            .remote_branches
            .iter()
            .find(|r| r.short_name == "origin/main")
            .expect("origin/main after incremental fetch");
        assert_eq!(fetched_origin_main.target_oid, new_remote_oid);
        let local_main_after_fetch = slow_fetch
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "main")
            .expect("local main after incremental fetch");
        let slow_ab = local_main_after_fetch
            .ahead_behind
            .expect("local main ahead_behind after incremental fetch");
        assert_eq!(slow_ab.ahead, 0);
        assert_eq!(slow_ab.behind, INCREMENTAL_COMMIT_COUNT as u32);

        // 在增量 Pull 前继续向裸远端推送 2 笔新的大对象提交，确保 Pull 阶段同样发生真实增量传输而非纯本地快进
        for idx in (INCREMENTAL_COMMIT_COUNT + 1)..=(INCREMENTAL_COMMIT_COUNT + 2) {
            let mut payload = Vec::with_capacity(INCREMENTAL_BLOB_BYTES);
            while payload.len() < INCREMENTAL_BLOB_BYTES {
                payload.extend_from_slice(&next_u64().to_le_bytes());
            }
            let rel_path = format!("incremental/payload_{idx:02}.bin");
            expected_blob_digests.push((rel_path.clone(), compute_sha256_hex(&payload)));
            fs::write(slow_pusher.join(&rel_path), &payload)
                .expect("write incremental pull large blob");
            run_isolated_git(&slow_pusher, slow_client.path(), &["add", "--", &rel_path]);
            let msg = format!("feat(slow): incremental pull large object #{idx}");
            run_isolated_git(&slow_pusher, slow_client.path(), &["commit", "-m", &msg]);
        }
        run_isolated_git(
            &slow_pusher,
            slow_client.path(),
            &["push", "origin", "main"],
        );
        let final_remote_oid = slow
            .remote()
            .ref_oid("refs/heads/main")
            .expect("final bare remote main OID before pull must exist");
        assert_ne!(
            final_remote_oid, new_remote_oid,
            "bare remote OID must advance again before incremental pull"
        );

        let pull_started_marker = slow_ctrl.join("started_pull.marker");
        fs::write(
            &upload_pack_cfg_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "gitBin": git_bin.as_str(),
                "startedMarkerPath": strip_windows_verbatim_prefix(&pull_started_marker)
                    .to_string_lossy()
                    .into_owned(),
                "chunkSize": 65_536,
                "delayMs": 1
            }))
            .expect("serialize slow_sync_cfg.json for pull"),
        )
        .expect("write slow_sync_cfg.json for pull");

        let complete_pull_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let cpf_sink = Arc::clone(&complete_pull_frames);
        let slow_pull = pull_remote_with_env(
            &slow_handle,
            PullRequest {
                repo_id: slow_repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b06-slow-incremental-pull-ok".to_string(),
                expected_state_version: slow_fetch.snapshot.state_version,
            },
            move |frame| {
                cpf_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
            &slow_envs,
            None,
        )
        .await
        .expect("incremental pull after large-object fetch must succeed");
        assert!(
            pull_started_marker.exists(),
            "incremental pull must invoke upload-pack to transfer newly pushed remote objects"
        );
        assert!(!slow_pull.has_conflicts);
        assert_eq!(
            slow_pull.snapshot.head_oid.as_deref(),
            Some(final_remote_oid.as_str())
        );
        let captured_complete_pull = complete_pull_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_sync_frame_stream_invariants(
            &captured_complete_pull,
            "op-b06-slow-incremental-pull-ok",
            "completed",
        );

        // 校验全部 10 个新增大对象文件已完整拉取并落盘到工作区
        for (rel_path, expected_digest) in &expected_blob_digests {
            let bytes = fs::read(slow_repo.join(rel_path))
                .unwrap_or_else(|err| panic!("missing pulled blob '{rel_path}': {err}"));
            assert_eq!(bytes.len(), INCREMENTAL_BLOB_BYTES);
            assert_eq!(
                compute_sha256_hex(&bytes),
                *expected_digest,
                "pulled blob '{rel_path}' content digest mismatch"
            );
        }

        let refs_check = commands::repo_list_refs_in_state(
            &state_arc,
            ListRefsRequest {
                repo_id: slow_repo_id.clone(),
            },
        )
        .await
        .expect("list_refs after incremental slow pull");
        assert_eq!(
            refs_check.head_oid.as_deref(),
            Some(final_remote_oid.as_str())
        );

        let _ = commands::repo_close_in_state(&state_arc, slow_repo_id).await;
        let _ = commands::repo_close_in_state(&state_arc, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// 测试用例 6（R1-P0-01 端到端集成回归）：`main` 与 `+main` 共存且远端 `main` 分叉时，
// 默认 Publish、默认 Push、显式 `+main` Push 及恶意继承 `remote.origin.push`/`mirror` 绝不覆盖远端 `refs/heads/main` 及无关引用
// ============================================================================

#[test]
fn test_r1_p0_01_plus_prefixed_branch_publish_and_push_never_force_overwrite_remote_main() {
    let _serial = WAVE_11B_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedSyncAppDataFixture::new("r1-p0-01");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        let dual = DualCloneFixture::new("r1-p0-01-plus-branch");
        let state = app_data_fixture.new_isolated_app_state();

        // 1. 在远端建立无关分支 `refs/heads/release/stable`，验证后续所有推送路径均绝不篡改或删除它
        let mut create_stable =
            dual.git_command(CloneSide::CloneB, &["checkout", "-b", "release/stable"]);
        assert!(create_stable
            .status()
            .expect("checkout release/stable in clone_b")
            .success());
        let _stable_commit = dual.commit_in_b(
            "release_stable.txt",
            b"unrelated remote branch payload\n",
            "chore(b): seed unrelated remote branch",
        );
        let mut push_stable =
            dual.git_command(CloneSide::CloneB, &["push", "-u", "origin", "release/stable"]);
        assert!(push_stable
            .status()
            .expect("push release/stable to bare remote")
            .success());
        let remote_stable_oid = dual
            .remote()
            .ref_oid("refs/heads/release/stable")
            .expect("remote refs/heads/release/stable OID must exist");

        let mut b_back_main = dual.git_command(CloneSide::CloneB, &["checkout", "main"]);
        assert!(b_back_main.status().expect("clone_b back to main").success());

        // 2. 使远端 `refs/heads/main` 与本地 `main` 真实分叉
        let remote_main_oid_before = dual.commit_in_b(
            "remote_main_diverge.txt",
            b"remote main tip that must never be overwritten\n",
            "feat(b): diverge remote main",
        );
        dual.push_b().expect("push diverged remote main");
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(remote_main_oid_before.as_str())
        );

        let local_main_oid = dual.commit_in_a(
            "local_main_diverge.txt",
            b"local main diverged commit\n",
            "feat(a): diverge local main",
        );
        assert_ne!(local_main_oid, remote_main_oid_before);

        // 3. 在 clone_a 同时保留本地 `main` 与合法分支 `+main`（当前检出 `+main`）
        let mut checkout_plus = dual.git_command(CloneSide::CloneA, &["checkout", "-b", "+main"]);
        assert!(checkout_plus
            .status()
            .expect("checkout -b +main in clone_a")
            .success());
        let plus_main_oid_1 = dual.commit_in_a(
            "plus_main_1.txt",
            b"commit on literal +main branch #1\n",
            "feat(a): commit on +main #1",
        );
        assert_ne!(plus_main_oid_1, local_main_oid);
        assert_ne!(plus_main_oid_1, remote_main_oid_before);
        assert!(
            dual.remote().ref_oid("refs/heads/+main").is_none(),
            "remote refs/heads/+main must not exist prior to publish"
        );

        let snap_0 = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open clone_a on +main");
        let repo_id = snap_0.repo_id.clone();
        assert_eq!(snap_0.head_branch.as_deref(), Some("+main"));

        // 4. 场景 A（核心回归点）：在 `+main` 上执行默认 Publish（`publish=true, branch_name=None, remote_name=None`）
        // 修复前代码会生成 `git push --progress --set-upstream -- origin +main`，将本地 `main` 强推覆盖远端 `refs/heads/main`；
        // 修复后必须使用显式非强推全路径 `refs/heads/+main:refs/heads/+main`，仅新建远端 `refs/heads/+main`，严禁覆盖远端 `refs/heads/main`！
        let pub_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let pub_sink = Arc::clone(&pub_frames);
        let pub_resp = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-r1-p0-01-publish-plus-main".to_string(),
                expected_state_version: snap_0.state_version,
            },
            move |frame| {
                pub_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect("default publish on +main must succeed with full non-force refspec");

        let captured_pub = pub_frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_sync_frame_stream_invariants(
            &captured_pub,
            "op-r1-p0-01-publish-plus-main",
            "completed",
        );
        assert!(!pub_resp.rejected_non_fast_forward);
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(remote_main_oid_before.as_str()),
            "R1-P0-01 violation: default publish on +main MUST NEVER overwrite diverged remote refs/heads/main"
        );
        assert_eq!(
            dual.remote()
                .ref_oid("refs/heads/release/stable")
                .as_deref(),
            Some(remote_stable_oid.as_str()),
            "unrelated remote refs/heads/release/stable must remain untouched after publish"
        );
        assert_eq!(
            dual.remote().ref_oid("refs/heads/+main").as_deref(),
            Some(plus_main_oid_1.as_str()),
            "default publish on +main must create remote refs/heads/+main at +main HEAD OID"
        );
        let published_plus = pub_resp
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "+main")
            .expect("local +main branch must exist in refs");
        assert_eq!(
            published_plus.upstream_full_name.as_deref(),
            Some("refs/remotes/origin/+main"),
            "publish on +main must bind upstream to refs/remotes/origin/+main"
        );

        // 5. 场景 B：在 `+main` 上继续提交后执行默认 Push（`publish=false, branch_name=None, remote_name=None`）
        let plus_main_oid_2 = dual.commit_in_a(
            "plus_main_2.txt",
            b"commit on literal +main branch #2\n",
            "feat(a): commit on +main #2",
        );
        let snap_push_2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before default push on +main");
        let push_default_resp = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r1-p0-01-default-push-plus-main".to_string(),
                expected_state_version: snap_push_2.state_version,
            },
            |_| {},
        )
        .await
        .expect("default push on +main must succeed via full non-force refspec");
        assert!(!push_default_resp.rejected_non_fast_forward);
        assert_eq!(
            dual.remote().ref_oid("refs/heads/+main").as_deref(),
            Some(plus_main_oid_2.as_str())
        );
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(remote_main_oid_before.as_str()),
            "default push on +main must leave remote refs/heads/main untouched"
        );
        assert_eq!(
            dual.remote()
                .ref_oid("refs/heads/release/stable")
                .as_deref(),
            Some(remote_stable_oid.as_str())
        );

        // 6. 场景 C：显式指定 `branch_name: Some("+main")` 的普通 Push 同样仅推进远端 `refs/heads/+main`
        let plus_main_oid_3 = dual.commit_in_a(
            "plus_main_3.txt",
            b"commit on literal +main branch #3\n",
            "feat(a): commit on +main #3",
        );
        let snap_push_3 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before explicit +main push");
        let push_explicit_resp = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("+main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r1-p0-01-explicit-push-plus-main".to_string(),
                expected_state_version: snap_push_3.state_version,
            },
            |_| {},
        )
        .await
        .expect("explicit push of +main must succeed via full non-force refspec");
        assert!(!push_explicit_resp.rejected_non_fast_forward);
        assert_eq!(
            dual.remote().ref_oid("refs/heads/+main").as_deref(),
            Some(plus_main_oid_3.as_str())
        );
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(remote_main_oid_before.as_str()),
            "explicit push of +main must leave remote refs/heads/main untouched"
        );
        assert_eq!(
            dual.remote()
                .ref_oid("refs/heads/release/stable")
                .as_deref(),
            Some(remote_stable_oid.as_str())
        );

        // 7. 场景 D：切回分叉本地 `main`，并注入 `remote.origin.push = +refs/heads/*:refs/heads/*` 与 `remote.origin.mirror = true`
        // 普通 Push 绝不可隐式继承强推或镜像删除无关远端引用，必须返回非快进拒绝且全部远端引用 OID 保持不变
        let mut back_to_main = dual.git_command(CloneSide::CloneA, &["checkout", "main"]);
        assert!(back_to_main
            .status()
            .expect("checkout diverged main in clone_a")
            .success());

        let mut set_force_push_cfg = dual.git_command(
            CloneSide::CloneA,
            &[
                "config",
                "--local",
                "remote.origin.push",
                "+refs/heads/*:refs/heads/*",
            ],
        );
        assert!(set_force_push_cfg
            .status()
            .expect("set remote.origin.push force refspec")
            .success());

        let snap_force_cfg = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before force-refspec config test");
        assert_eq!(snap_force_cfg.head_branch.as_deref(), Some("main"));

        let nff_force_cfg = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r1-p0-01-ignore-force-push-cfg".to_string(),
                expected_state_version: snap_force_cfg.state_version,
            },
            |_| {},
        )
        .await
        .expect("normal push with remote.origin.push=+... must return structured non-fast-forward rejection");
        assert!(
            nff_force_cfg.rejected_non_fast_forward,
            "normal push must ignore remote.origin.push force refspec and report rejected_non_fast_forward=true"
        );
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(remote_main_oid_before.as_str()),
            "remote refs/heads/main must not be force-overwritten via remote.origin.push"
        );
        assert_eq!(
            dual.remote().ref_oid("refs/heads/+main").as_deref(),
            Some(plus_main_oid_3.as_str())
        );
        assert_eq!(
            dual.remote()
                .ref_oid("refs/heads/release/stable")
                .as_deref(),
            Some(remote_stable_oid.as_str())
        );

        let mut set_mirror_cfg = dual.git_command(
            CloneSide::CloneA,
            &["config", "--local", "remote.origin.mirror", "true"],
        );
        assert!(set_mirror_cfg
            .status()
            .expect("set remote.origin.mirror=true")
            .success());

        let nff_mirror_cfg = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r1-p0-01-ignore-mirror-cfg".to_string(),
                expected_state_version: nff_force_cfg.snapshot.state_version,
            },
            |_| {},
        )
        .await
        .expect("normal push with remote.origin.mirror=true must return structured non-fast-forward rejection");
        assert!(
            nff_mirror_cfg.rejected_non_fast_forward,
            "normal push must disable remote.origin.mirror and report rejected_non_fast_forward=true"
        );
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(remote_main_oid_before.as_str()),
            "remote refs/heads/main must not be overwritten via remote.origin.mirror"
        );
        assert_eq!(
            dual.remote().ref_oid("refs/heads/+main").as_deref(),
            Some(plus_main_oid_3.as_str()),
            "remote refs/heads/+main must remain intact"
        );
        assert_eq!(
            dual.remote()
                .ref_oid("refs/heads/release/stable")
                .as_deref(),
            Some(remote_stable_oid.as_str()),
            "unrelated remote refs/heads/release/stable must never be deleted via remote.origin.mirror"
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// 测试用例 7（RES-R1-P1-04 裁定三）：审计正式开仓与 Fetch 的生效 Git 子进程环境，证明绝不继承宿主 HOME
// ============================================================================

#[test]
fn test_res_r2_p1_04_wave11b_open_and_fetch_enforce_isolated_git_env_without_host_home() {
    let _serial = WAVE_11B_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedSyncAppDataFixture::new("res-r2-p1-04-env-audit");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        let dual = DualCloneFixture::new("res-r2-p1-04-env-audit");
        let _remote_oid = dual.commit_in_b(
            "env_audit.txt",
            b"env audit payload\n",
            "feat(b): env audit commit",
        );
        dual.push_b().expect("push env audit commit");

        let spy_dir = ExclusiveTempDir::new_or_panic("turret-wave11b-env-spy");
        let spy_bin_dir = spy_dir.path().join("bin");
        fs::create_dir_all(&spy_bin_dir).expect("create spy bin dir");
        let spy_log = spy_dir.path().join("git_env_audit.jsonl");
        fs::write(&spy_log, b"").expect("init spy log");
        let py_bin = resolve_python3_for_test(&EnvFixState::new());
        let real_git_bin = EnvFixState::new().resolve_git_program(None);
        let spy_py = spy_dir.path().join("git_env_spy.py");
        let spy_cfg = spy_dir.path().join("git_env_spy_cfg.json");

        let spy_py_src = r#"import json, os, subprocess, sys
cfg = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "git_env_spy_cfg.json"), "r", encoding="utf-8"))
rec = {
    "argv": sys.argv[1:],
    "home": os.environ.get("HOME"),
    "userprofile": os.environ.get("USERPROFILE"),
    "xdgConfigHome": os.environ.get("XDG_CONFIG_HOME"),
    "gitConfigGlobal": os.environ.get("GIT_CONFIG_GLOBAL"),
    "gitConfigSystem": os.environ.get("GIT_CONFIG_SYSTEM"),
    "gitConfigNosystem": os.environ.get("GIT_CONFIG_NOSYSTEM"),
}
with open(cfg["logPath"], "a", encoding="utf-8") as f:
    f.write(json.dumps(rec) + "\n")
    f.flush()
kw = {}
cnw = getattr(subprocess, "CREATE_NO_WINDOW", 0)
if cnw:
    kw["creationflags"] = cnw
proc = subprocess.run([cfg["realGit"]] + sys.argv[1:], **kw)
sys.exit(proc.returncode)
"#;
        fs::write(&spy_py, spy_py_src.as_bytes()).expect("write git_env_spy.py");
        fs::write(
            &spy_cfg,
            serde_json::to_vec_pretty(&serde_json::json!({
                "realGit": real_git_bin,
                "logPath": strip_windows_verbatim_prefix(&spy_log).to_string_lossy(),
            }))
            .expect("serialize spy cfg"),
        )
        .expect("write git_env_spy_cfg.json");

        let wrapper_path = match current_platform() {
            PlatformTarget::Windows => {
                let p = spy_bin_dir.join("git.cmd");
                fs::write(
                    &p,
                    format!(
                        "@echo off\r\n\"{}\" -u \"{}\" %*\r\n",
                        strip_windows_verbatim_prefix(&py_bin).display(),
                        strip_windows_verbatim_prefix(&spy_py).display()
                    ),
                )
                .expect("write git.cmd");
                p
            }
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let p = spy_bin_dir.join("git");
                let py_q = py_bin.to_string_lossy().replace('\'', "'\"'\"'");
                let sc_q = spy_py.to_string_lossy().replace('\'', "'\"'\"'");
                fs::write(&p, format!("#!/bin/sh\nexec '{py_q}' -u '{sc_q}' \"$@\"\n"))
                    .expect("write git wrapper");
                set_executable_permissions(&p).expect("chmod git wrapper");
                p
            }
        };
        let _ = &wrapper_path;

        let spy_env = EnvFixState::with_prepended_path_for_test(spy_bin_dir);
        let state = app_data_fixture.new_isolated_app_state_with_env(spy_env);

        let iso_envs = app_data_fixture.isolated_git_envs();
        let expected_home = iso_envs
            .iter()
            .find(|(k, _)| k == "HOME")
            .map(|(_, v)| canonicalize_path_within_fixture(Path::new(v)))
            .expect("expected isolated HOME");
        let expected_global = iso_envs
            .iter()
            .find(|(k, _)| k == "GIT_CONFIG_GLOBAL")
            .map(|(_, v)| canonicalize_path_within_fixture(Path::new(v)))
            .expect("expected isolated GIT_CONFIG_GLOBAL");
        let host_home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(|v| canonicalize_path_within_fixture(Path::new(&v)));

        let opened = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open repo with audited isolated git env");
        let repo_id = opened.repo_id.clone();

        let _fetch = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-res-r2-p1-04-audit-fetch".to_string(),
                expected_state_version: opened.state_version,
            },
            |_| {},
        )
        .await
        .expect("fetch with audited isolated git env");

        #[derive(Debug, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AuditedGitEnvEntry {
            argv: Vec<String>,
            home: Option<String>,
            userprofile: Option<String>,
            xdg_config_home: Option<String>,
            git_config_global: Option<String>,
            git_config_nosystem: Option<String>,
        }

        let log_raw = fs::read_to_string(&spy_log).expect("read git_env_audit.jsonl");
        let entries: Vec<AuditedGitEnvEntry> = log_raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("parse audited git env json"))
            .collect();
        assert!(
            entries.len() >= 2,
            "expected multiple real Git subprocesses during open + fetch, got: {entries:?}"
        );
        assert!(
            entries.iter().any(|e| e.argv.iter().any(|a| a == "fetch")),
            "must observe real fetch subprocess in env audit: {entries:?}"
        );
        for entry in &entries {
            let child_home = entry
                .home
                .as_deref()
                .map(|s| canonicalize_path_within_fixture(Path::new(s)))
                .expect("every Git subprocess must have isolated HOME");
            let child_up = entry
                .userprofile
                .as_deref()
                .map(|s| canonicalize_path_within_fixture(Path::new(s)))
                .expect("every Git subprocess must have isolated USERPROFILE");
            let child_global = entry
                .git_config_global
                .as_deref()
                .map(|s| canonicalize_path_within_fixture(Path::new(s)))
                .expect("every Git subprocess must have isolated GIT_CONFIG_GLOBAL");
            assert_eq!(
                child_home, expected_home,
                "child HOME must match isolated dir: {entry:?}"
            );
            assert_eq!(
                child_up, expected_home,
                "child USERPROFILE must match isolated dir: {entry:?}"
            );
            assert_eq!(
                child_global, expected_global,
                "child GIT_CONFIG_GLOBAL must match isolated file: {entry:?}"
            );
            assert!(
                entry
                    .xdg_config_home
                    .as_deref()
                    .is_some_and(|v| !v.is_empty()),
                "child XDG_CONFIG_HOME must be isolated: {entry:?}"
            );
            assert_eq!(
                entry.git_config_nosystem.as_deref(),
                Some("1"),
                "child GIT_CONFIG_NOSYSTEM must be 1: {entry:?}"
            );
            if let Some(ref hh) = host_home {
                assert_ne!(
                    &child_home, hh,
                    "RES-R1-P1-04: child Git subprocess must NEVER inherit host HOME"
                );
            }
        }

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });
    app_data_fixture.assert_isolated_unchanged();
}
