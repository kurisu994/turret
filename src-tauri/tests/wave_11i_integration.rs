//! 波次 11I · M1.1 端到端全链路集成验收测试套件（R2 定向收口强化版）
//!
//! 完整自动化覆盖 `docs/IMPLEMENTATION_PLAN.md` 11I 原文与 G-M1.1 核心闭环：
//! 1. Bookmarks 经正式命令层执行真实限速本地 Clone 中断（未完成 Receiving 取消、整树退出、半成品清树、无假书签、原有路径不受损），
//!    再对同一源仓原路径完整重克、校验流式帧与原生 HEAD、登记进目标分组并模拟独立实例重启验证持久化；
//! 2. 经 `Barrier` 证明两独立仓真正并发开窗与并发提交，通过跨平台原生 `GitArgvSpy` 与逐次 Q11 审计分别经 `git config --local`
//!    设置不同单仓身份（user.name / user.email / commit.gpgSign），核对作者与隔离 GPG 验签及六项全量隔离；
//! 3. 浏览非当前分支（HEAD 不变）、显式 Checkout、Amend（无新暂存仅改说明保持树且原生回读标题正文、已推送提示）、无上游分支 Publish 建跟踪；
//! 4. 另一克隆推进远端后分别走 Pull Merge 与 Pull --rebase，并全部经正式 `action_dispatch_in_state` 完成冲突 Abort / Continue 恢复与精确双父 OID / 磁盘内容 / refs 一致性核对；
//! 5. 多仓并发开窗与并发推进远端 Fetch 不串流（非空/连续 seq/唯一终态）、跨平台受控前台认证（HTTP Askpass `AuthWaiting` 与跨平台 Python SSH 传输替身前后台对比/成功/等待期取消）、
//!    同路径 `fs::rename` 物理替换交付漂移拦截（纯净 `request_id` 无隐式协议）以及 scoped 活跃同步操作零残留断言。
//!
//! 隔离红线：绝不读写真实用户应用数据目录或真实宿主 `~/.gitconfig`，全程使用独立隔离目录、固定时间戳、统一平台进程策略与诱饵哨兵。

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use crate::support::m11_fixtures::{
    audit_gitconfig_file_readonly, BareRemoteFixture, HostGitConfigAuditSnapshot,
    SlowTransportFixture,
};

use turret_lib::env_fix::EnvFixState;
use turret_lib::git::cli_writer::{
    active_sync_operation_count_for_repo, is_sync_operation_active, CloneTestHooks,
};
use turret_lib::ipc::{
    is_allowed_repo_identity_git_key, validate_clone_stream_frame, validate_sync_stream_frame,
    AmendBaselineRequest, AppError, AppErrorCode, BookmarkMutationRequest, BranchCreateRequest,
    CheckoutRefRequest, CloneCancelRequest, CloneCleanupStatus, ClonePhase, CloneRepoRequest,
    CloneStreamFrame, CloneTerminalKind, CommitDetailRequest, CommitHistoryRequest, CommitRequest,
    FetchRequest, GpgSignFieldPatch, GpgSignSetting, HeadKind, IdentityValueOrigin,
    ListRefsRequest, PullRequest, PullStrategy, PushRequest, RefSelectionIntent,
    RepoIdentityRequest, RepoIdentitySnapshot, RepoIdentityUpdateRequest,
    RepoIdentityUpdateResponse, RepoOperationKind, StagePathsRequest, StringFieldPatch,
    SyncAuthMode, SyncStreamFrame, WindowFocusOutcome, WindowFocusRequest,
};
use turret_lib::platform::{
    build_git_command_spec, build_std_command_os, current_platform, default_git_program,
    is_executable_file, is_process_alive, is_symlink_or_reparse_point, normalize_os_path,
    set_executable_permissions, AuthMode, ExclusiveTempDir, OsCommandSpec, PathResolutionMode,
    PlatformTarget,
};
use turret_lib::{
    commands, dispatch_action_envelope_to_targets, focus_or_open_repo_in_state_with_window_creator,
    ActionTargetWindow, AppState,
};

const FIXED_GIT_DATE_11I: &str = "1720000100 +0000";

/// 构造多线程 Tokio 运行时（遵守禁用 Tokio 宏约定）
fn build_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime for wave_11i")
}

/// 剥离 Windows 扩展前缀 `\\?\` / `\\?\UNC\`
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

/// 将本地绝对路径编码为跨平台 `file://` URL
fn path_to_file_url(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cleaned = strip_windows_verbatim_prefix(&resolved);
    let raw = cleaned.to_string_lossy().replace('\\', "/");
    if raw.starts_with('/') {
        format!("file://{raw}")
    } else {
        format!("file:///{raw}")
    }
}

/// 纯标准库 SHA-256 十六进制摘要（用于 Q11 全量文件与诱饵哨兵哈希校验）
fn sha256_hex(data: &[u8]) -> String {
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

/// 采集指定目录完整文件与符号链接/重解析点 SHA-256 清单（`skip_dot_git == true` 时排除 `.git`；任何目录或条目读取失败均显式 panic）
fn capture_dir_manifest(root: &Path, skip_dot_git: bool) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, skip_dot_git: bool, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
            .unwrap_or_else(|err| panic!("read dir '{}' for 11I manifest: {err}", dir.display()))
            .map(|res| {
                res.unwrap_or_else(|err| {
                    panic!(
                        "read dir entry under '{}' for 11I manifest: {err}",
                        dir.display()
                    )
                })
            })
            .collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name();
            if skip_dot_git && dir == base && name == ".git" {
                continue;
            }
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("strip manifest base")
                .to_string_lossy()
                .replace('\\', "/");
            let meta = fs::symlink_metadata(&path).unwrap_or_else(|err| {
                panic!(
                    "symlink_metadata '{}' for 11I manifest: {err}",
                    path.display()
                )
            });
            let is_link = meta.file_type().is_symlink()
                || is_symlink_or_reparse_point(&path).unwrap_or_else(|err| {
                    panic!(
                        "is_symlink_or_reparse_point '{}' for 11I manifest: {err}",
                        path.display()
                    )
                });
            if is_link {
                // I-R2-P1-10：恢复 read_link 失败即显式失败，禁止用 "<reparse>" 占位值掩盖目标差异
                let target = fs::read_link(&path).unwrap_or_else(|err| {
                    panic!(
                        "read_link '{}' for 11I manifest must not fail: {err}",
                        path.display()
                    )
                });
                out.insert(
                    rel,
                    format!("symlink:{}", target.to_string_lossy().replace('\\', "/")),
                );
            } else if meta.file_type().is_dir() {
                walk(base, &path, skip_dot_git, out);
            } else if meta.file_type().is_file() {
                let bytes = fs::read(&path).unwrap_or_else(|err| {
                    panic!("read '{}' for 11I manifest: {err}", path.display())
                });
                out.insert(rel, format!("file:{}", sha256_hex(&bytes)));
            } else {
                out.insert(rel, format!("other:{:?}", meta.file_type()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, skip_dot_git, &mut out);
    out
}

fn diff_manifests(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let mut diff = BTreeSet::new();
    for (k, v) in before {
        if after.get(k) != Some(v) {
            diff.insert(k.clone());
        }
    }
    for k in after.keys() {
        if !before.contains_key(k) {
            diff.insert(k.clone());
        }
    }
    diff
}

/// 11I 全隔离环境夹具：隔离应用数据目录、诱饵 `bookmarks.json`、隔离全局/系统 gitconfig 与诱饵 `decoy-home/.gitconfig`
struct Isolated11IFixture {
    _root_guard: ExclusiveTempDir,
    root: PathBuf,
    active_data_dir: PathBuf,
    decoy_bookmarks_path: PathBuf,
    decoy_bookmarks_sha_before: String,
    decoy_gitconfig_path: PathBuf,
    decoy_gitconfig_before: HostGitConfigAuditSnapshot,
    home_dir: PathBuf,
    xdg_dir: PathBuf,
    global_cfg_path: PathBuf,
    system_cfg_path: PathBuf,
}

impl Isolated11IFixture {
    fn new(label: &str, global_cfg_content: &str) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-11i-{label}"));
        let root =
            fs::canonicalize(root_guard.path()).unwrap_or_else(|_| root_guard.path().to_path_buf());
        let active_data_dir = root.join("active-app-data");
        let decoy_data_dir = root.join("decoy-app-data");
        let decoy_home_dir = root.join("decoy-home");
        let home_dir = root.join("iso-home");
        let xdg_dir = root.join("iso-xdg");
        for dir in [
            &active_data_dir,
            &decoy_data_dir,
            &decoy_home_dir,
            &home_dir,
            &xdg_dir,
        ] {
            fs::create_dir_all(dir).expect("create isolated 11I directory");
        }

        let decoy_bookmarks_path = decoy_data_dir.join("bookmarks.json");
        let decoy_bm_bytes = serde_json::to_vec_pretty(&json!({
            "schemaVersion": 1,
            "folders": [],
            "bookmarks": [{
                "id": "decoy-11i-bm",
                "name": "Decoy 11I Protected",
                "worktreePath": "/decoy/nonexistent/11i",
                "canonicalGitDirPath": "/decoy/nonexistent/11i/.git",
                "folderId": null,
                "sortOrder": 0,
                "addedAtMs": 1_720_000_000_000_u64,
                "summary": null
            }],
            "recents": []
        }))
        .expect("serialize decoy bookmarks");
        fs::write(&decoy_bookmarks_path, &decoy_bm_bytes).expect("write decoy bookmarks");
        let decoy_bookmarks_sha_before = sha256_hex(&decoy_bm_bytes);

        let decoy_gitconfig_path = decoy_home_dir.join(".gitconfig");
        fs::write(
            &decoy_gitconfig_path,
            b"[user]\n\tname = Decoy Host Sentinel\n\temail = decoy@invalid.local\n",
        )
        .expect("write decoy .gitconfig");
        let decoy_gitconfig_before =
            audit_gitconfig_file_readonly(&decoy_gitconfig_path).expect("audit decoy .gitconfig");

        let global_cfg_path = root.join("isolated-global.gitconfig");
        let system_cfg_path = root.join("isolated-system.gitconfig");
        fs::write(&global_cfg_path, global_cfg_content).expect("write isolated global gitconfig");
        fs::write(&system_cfg_path, b"").expect("write isolated system gitconfig");

        Self {
            _root_guard: root_guard,
            root,
            active_data_dir,
            decoy_bookmarks_path,
            decoy_bookmarks_sha_before,
            decoy_gitconfig_path,
            decoy_gitconfig_before,
            home_dir,
            xdg_dir,
            global_cfg_path,
            system_cfg_path,
        }
    }

    /// 受控隔离 Git 环境变量（统一注入固定提交时间戳，绝不注入 `GIT_AUTHOR_NAME`/`EMAIL` 以保留单仓身份配置真值）
    fn git_env_overrides(&self) -> Vec<(OsString, OsString)> {
        vec![
            (
                OsString::from("HOME"),
                strip_windows_verbatim_prefix(&self.home_dir).into_os_string(),
            ),
            (
                OsString::from("USERPROFILE"),
                strip_windows_verbatim_prefix(&self.home_dir).into_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                strip_windows_verbatim_prefix(&self.xdg_dir).into_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                strip_windows_verbatim_prefix(&self.global_cfg_path).into_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                strip_windows_verbatim_prefix(&self.system_cfg_path).into_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from(FIXED_GIT_DATE_11I),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from(FIXED_GIT_DATE_11I),
            ),
        ]
    }

    /// 构造经统一平台进程策略封装的隔离 Git 命令
    fn build_git_cmd(&self, cwd: &Path, args: &[&str], readonly: bool) -> Command {
        let spec = build_git_command_spec(
            current_platform(),
            None,
            &[],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let mut full_args = Vec::with_capacity(args.len() + 1);
        if readonly {
            full_args.push(OsString::from("--no-optional-locks"));
        }
        for arg in args {
            full_args.push(OsString::from(arg));
        }
        let os_spec = OsCommandSpec {
            program: OsString::from(default_git_program(current_platform())),
            args: full_args,
            cwd: Some(cwd.to_path_buf()),
            policy: spec.policy,
        };
        let mut cmd = build_std_command_os(&os_spec);
        // I-R2-P2-03：禁止在 `build_std_command_os` 之后再次调用 `strip_inherited_git_env` 抹除平台策略已注入的后台 `GIT_SSH_COMMAND`
        for (k, v) in self.git_env_overrides() {
            cmd.env(k, v);
        }
        if readonly {
            cmd.env("GIT_OPTIONAL_LOCKS", "0");
        }
        cmd.env("LC_ALL", "C").env("LANG", "C");
        cmd
    }

    fn run_git_ok(&self, cwd: &Path, args: &[&str], readonly: bool) -> String {
        let out = self
            .build_git_cmd(cwd, args, readonly)
            .output()
            .unwrap_or_else(|err| panic!("spawn git {args:?} failed: {err}"));
        assert!(
            out.status.success(),
            "git {args:?} failed in {}:\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// 只读探针读取 `--local --list --null` 完整键映射（供 Q11 逐次键差集审计）
    fn read_local_config_map(&self, repo_dir: &Path) -> BTreeMap<String, Vec<String>> {
        let out = self
            .build_git_cmd(repo_dir, &["config", "--local", "--list", "--null"], true)
            .output()
            .expect("spawn git config --local --list --null");
        assert!(
            out.status.success(),
            "git config --local --list --null failed in {}: {}",
            repo_dir.display(),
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

    /// 只读探针读取 `--show-scope --show-origin --list --null` 完整来源映射（供 Q11 来源隔离审计）
    fn read_origin_config_map(
        &self,
        repo_dir: &Path,
    ) -> BTreeMap<(String, String, String), Vec<String>> {
        let out = self
            .build_git_cmd(
                repo_dir,
                &[
                    "config",
                    "--show-scope",
                    "--show-origin",
                    "--list",
                    "--null",
                ],
                true,
            )
            .output()
            .expect("spawn git config --show-scope --show-origin --list --null");
        assert!(
            out.status.success(),
            "git config --show-scope --show-origin --list --null failed in {}: {}",
            repo_dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let parts: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
        let non_empty_len = if parts.last().is_some_and(|p| p.is_empty()) {
            parts.len().saturating_sub(1)
        } else {
            parts.len()
        };
        assert_eq!(non_empty_len % 3, 0, "expected NUL-delimited 3-tuples");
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

    fn assert_isolated_unchanged(&self) {
        let decoy_bm_after = sha256_hex(
            &fs::read(&self.decoy_bookmarks_path).expect("read decoy bookmarks after test"),
        );
        assert_eq!(
            decoy_bm_after, self.decoy_bookmarks_sha_before,
            "isolated decoy bookmarks.json must remain byte-for-byte unchanged"
        );
        let decoy_git_after = audit_gitconfig_file_readonly(&self.decoy_gitconfig_path)
            .expect("audit decoy .gitconfig after test");
        assert_eq!(
            decoy_git_after, self.decoy_gitconfig_before,
            "isolated decoy .gitconfig must remain byte-for-byte unchanged"
        );
    }
}

/// 跨平台（POSIX + Windows）编译零依赖原生 `git` / `git.exe` 透明审计间谍二进制字节（零平台 `#[cfg]`；Windows 内层真实 git 严格附加 `CREATE_NO_WINDOW`，I-R2-P1-13）
fn build_11i_cross_platform_git_spy_binary_bytes() -> &'static [u8] {
    static SPY_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    SPY_BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-11i-git-spy-build");
        let src_path = build_dir.path().join("spy_11i.rs");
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
    let opt_env = |name: &str| -> String {{
        match env::var(name) {{
            Ok(v) => esc(&v),
            Err(_) => "null".to_string(),
        }}
    }};
    let opt_locks = env::var("GIT_OPTIONAL_LOCKS").unwrap_or_default();
    let record = format!(
        "{{{{ \"cwd\":{{}},\"argv\":[{{}}],\"optionalLocks\":{{}},\"innerCreateNoWindow\":{inner_cnw_lit},\"home\":{{}},\"userprofile\":{{}},\"xdgConfigHome\":{{}},\"gitConfigGlobal\":{{}},\"gitConfigSystem\":{{}},\"gitConfigNosystem\":{{}},\"gitConfigCount\":{{}},\"gitConfigParameters\":{{}},\"gitDir\":{{}},\"gitWorkTree\":{{}},\"gitCommonDir\":{{}}}}}}\n",
        esc(&cwd),
        argv_json.join(","),
        esc(&opt_locks),
        opt_env("HOME"),
        opt_env("USERPROFILE"),
        opt_env("XDG_CONFIG_HOME"),
        opt_env("GIT_CONFIG_GLOBAL"),
        opt_env("GIT_CONFIG_SYSTEM"),
        opt_env("GIT_CONFIG_NOSYSTEM"),
        opt_env("GIT_CONFIG_COUNT"),
        opt_env("GIT_CONFIG_PARAMETERS"),
        opt_env("GIT_DIR"),
        opt_env("GIT_WORK_TREE"),
        opt_env("GIT_COMMON_DIR"),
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
        fs::write(&src_path, spy_source).expect("write spy_11i.rs");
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
            .expect("invoke rustc to compile cross-platform 11i git spy");
        assert!(
            out.status.success(),
            "compiling 11i cross-platform git spy failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        fs::read(&out_path).expect("read compiled 11i git spy binary")
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wave11IGitArgvEntry {
    cwd: String,
    argv: Vec<String>,
    optional_locks: Option<String>,
    #[serde(default)]
    inner_create_no_window: bool,
    #[serde(default)]
    home: Option<String>,
    #[serde(default)]
    userprofile: Option<String>,
    #[serde(default)]
    xdg_config_home: Option<String>,
    #[serde(default)]
    git_config_global: Option<String>,
    #[serde(default)]
    git_config_system: Option<String>,
    #[serde(default)]
    git_config_nosystem: Option<String>,
    #[serde(default)]
    git_config_count: Option<String>,
    #[serde(default)]
    git_config_parameters: Option<String>,
    #[serde(default)]
    git_dir: Option<String>,
    #[serde(default)]
    git_work_tree: Option<String>,
    #[serde(default)]
    git_common_dir: Option<String>,
}

/// RES-R1-P2-02：带总截止时间与超时强制 `.abort()` 回收机制的并发双任务等待辅助（零 Tokio 禁用宏）
async fn join_pair_bounded<A, B>(
    label: &str,
    timeout: Duration,
    mut task_a: tokio::task::JoinHandle<A>,
    mut task_b: tokio::task::JoinHandle<B>,
) -> (A, B) {
    let deadline = Instant::now() + timeout;
    let res_a = tokio::time::timeout(
        deadline.saturating_duration_since(Instant::now()),
        &mut task_a,
    )
    .await;
    let res_b = tokio::time::timeout(
        deadline.saturating_duration_since(Instant::now()),
        &mut task_b,
    )
    .await;
    if res_a.is_err() || res_b.is_err() {
        task_a.abort();
        task_b.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut task_a).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut task_b).await;
        assert!(
            task_a.is_finished() && task_b.is_finished(),
            "RES-R1-P2-02 ({label}): aborted concurrent tasks must finish cleanly"
        );
        panic!(
            "RES-R1-P2-02 ({label}): concurrent task pair timed out after {:?} (a_done={}, b_done={})",
            timeout,
            res_a.is_ok(),
            res_b.is_ok()
        );
    }
    let val_a = res_a
        .expect("res_a ok")
        .unwrap_or_else(|e| panic!("RES-R1-P2-02 ({label}): join task A failed: {e}"));
    let val_b = res_b
        .expect("res_b ok")
        .unwrap_or_else(|e| panic!("RES-R1-P2-02 ({label}): join task B failed: {e}"));
    (val_a, val_b)
}

/// I-R2-P2-02：带固定有界超时与跨任务失败快速唤醒的并发双任务屏障（纯 `poll_fn` + `Notify`，零 Tokio 禁用宏）：
/// 任一任务在抵达屏障前失败或触发 Drop，立即置位 `aborted` 并唤醒对端终止等待，彻底杜绝单侧失败导致永久挂死。
struct BoundedPairBarrier {
    arrived: AtomicUsize,
    aborted: AtomicBool,
    notify: tokio::sync::Notify,
    timeout: Duration,
    label: &'static str,
}

impl BoundedPairBarrier {
    fn new(label: &'static str, timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            arrived: AtomicUsize::new(0),
            aborted: AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
            timeout,
            label,
        })
    }

    fn abort(&self) {
        if !self.aborted.swap(true, Ordering::SeqCst) {
            self.notify.notify_waiters();
        }
    }

    async fn wait(&self) -> Result<(), String> {
        let count = self.arrived.fetch_add(1, Ordering::SeqCst) + 1;
        if count >= 2 {
            self.notify.notify_waiters();
            return if self.aborted.load(Ordering::Acquire) {
                Err(format!("barrier '{}' aborted by peer failure", self.label))
            } else {
                Ok(())
            };
        }
        let mut sleep_fut = std::pin::pin!(tokio::time::sleep(self.timeout));
        loop {
            let notified = self.notify.notified();
            let mut notified_pin = std::pin::pin!(notified);
            notified_pin.as_mut().enable();
            if self.aborted.load(Ordering::Acquire) {
                return Err(format!("barrier '{}' aborted by peer failure", self.label));
            }
            if self.arrived.load(Ordering::Acquire) >= 2 {
                return Ok(());
            }
            let woke = std::future::poll_fn(|cx| {
                if self.aborted.load(Ordering::Acquire) {
                    return std::task::Poll::Ready(Err(format!(
                        "barrier '{}' aborted by peer failure",
                        self.label
                    )));
                }
                if self.arrived.load(Ordering::Acquire) >= 2 {
                    return std::task::Poll::Ready(Ok(true));
                }
                if notified_pin.as_mut().poll(cx).is_ready() {
                    return std::task::Poll::Ready(Ok(false));
                }
                if sleep_fut.as_mut().poll(cx).is_ready() {
                    return std::task::Poll::Ready(Err(format!(
                        "barrier '{}' timed out after {:?}",
                        self.label, self.timeout
                    )));
                }
                std::task::Poll::Pending
            })
            .await?;
            if woke {
                return Ok(());
            }
        }
    }
}

struct BarrierAbortGuard {
    barrier: Arc<BoundedPairBarrier>,
    armed: bool,
}

impl BarrierAbortGuard {
    fn new(barrier: Arc<BoundedPairBarrier>) -> Self {
        Self {
            barrier,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for BarrierAbortGuard {
    fn drop(&mut self) {
        if self.armed {
            self.barrier.abort();
        }
    }
}

/// 跨平台原生 `git` / `git.exe` 透明审计间谍（零 Windows 条件跳过，恒活跃）
struct Wave11IGitArgvSpy {
    _dir: ExclusiveTempDir,
    log_path: PathBuf,
    env_state: EnvFixState,
}

impl Wave11IGitArgvSpy {
    fn create() -> Self {
        let dir = ExclusiveTempDir::new_or_panic("turret-11i-git-spy");
        let base_env = EnvFixState::new();
        let log_path = dir.path().join("git_argv_spy.jsonl");
        fs::write(&log_path, b"").expect("init 11i git spy jsonl");

        let real_git_bin = base_env.resolve_git_program(None);
        let spy_bin_dir = dir.path().join("bin");
        fs::create_dir_all(&spy_bin_dir).expect("create 11i git spy bin dir");
        let exe_name = if current_platform() == PlatformTarget::Windows {
            "git.exe"
        } else {
            "git"
        };
        let wrapper_path = spy_bin_dir.join(exe_name);
        fs::write(
            &wrapper_path,
            build_11i_cross_platform_git_spy_binary_bytes(),
        )
        .expect("write native cross-platform 11i git spy binary");
        if current_platform() != PlatformTarget::Windows {
            set_executable_permissions(&wrapper_path).expect("chmod +x 11i git spy binary");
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
        assert_eq!(
            Path::new(&spy_env.resolve_git_program(None)),
            wrapper_path.as_path(),
            "EnvFixState::with_prepended_path_for_test must resolve native 11i git spy binary"
        );
        Self {
            _dir: dir,
            log_path,
            env_state: spy_env,
        }
    }

    fn env_state(&self) -> EnvFixState {
        self.env_state.clone()
    }

    fn read_entries(&self) -> Vec<Wave11IGitArgvEntry> {
        let raw = fs::read_to_string(&self.log_path).unwrap_or_default();
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                serde_json::from_str::<Wave11IGitArgvEntry>(l)
                    .unwrap_or_else(|e| panic!("parse 11i spy entry '{l}': {e}"))
            })
            .collect()
    }
}

/// 审计单次 `git config` 子进程 argv：禁止任何非 `--local` 写作用域，返回写入的白名单键名（只读返回 `None`）
fn audit_11i_git_config_argv_written_key(argv: &[String], label: &str) -> Option<String> {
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
            "11I Q11 argv violation ({label}): forbidden scope/file flag '{arg}' in {argv:?}"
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
    assert!(
        cfg_args.iter().any(|a| a == "--local"),
        "11I Q11 argv violation ({label}): git config write missing --local: {argv:?}"
    );
    let mut pos_args = Vec::new();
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
        panic!("11I Q11 argv violation ({label}): git config write missing key: {argv:?}")
    });
    assert!(
        is_allowed_repo_identity_git_key(key),
        "11I Q11 argv violation ({label}): non-allowlisted key '{key}': {argv:?}"
    );
    Some(key.to_ascii_lowercase())
}

fn expected_non_keep_keys(req: &RepoIdentityUpdateRequest) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if !matches!(req.user_name, StringFieldPatch::Keep) {
        out.insert("user.name".to_string());
    }
    if !matches!(req.user_email, StringFieldPatch::Keep) {
        out.insert("user.email".to_string());
    }
    if !matches!(req.gpg_sign, GpgSignFieldPatch::Keep) {
        out.insert("commit.gpgsign".to_string());
    }
    out
}

/// 根据独立 `--show-scope --show-origin --list --null` 查询结果推算某配置键的本地值、生效值与预期来源（RES-R1-P1-06）
fn resolve_independent_config_key_truth(
    origin_map: &BTreeMap<(String, String, String), Vec<String>>,
    key_lower: &str,
) -> (Option<String>, Option<String>, IdentityValueOrigin) {
    let local_val = origin_map
        .iter()
        .filter(|((scope, _, k), _)| scope == "local" && k == key_lower)
        .flat_map(|(_, vals)| vals.iter())
        .next_back()
        .cloned();
    // Git 优先级：command > worktree > local > global > system
    let priority = ["worktree", "local", "global", "system"];
    for scope_name in priority {
        if let Some(val) = origin_map
            .iter()
            .filter(|((scope, _, k), _)| scope == scope_name && k == key_lower)
            .flat_map(|(_, vals)| vals.iter())
            .next_back()
            .cloned()
        {
            let origin = match scope_name {
                "worktree" | "local" => IdentityValueOrigin::Local,
                "global" => IdentityValueOrigin::Global,
                "system" => IdentityValueOrigin::System,
                _ => IdentityValueOrigin::Inherited,
            };
            return (local_val, Some(val), origin);
        }
    }
    (local_val, None, IdentityValueOrigin::Unset)
}

struct Q11ReadAuditBefore {
    target_canon: PathBuf,
    expected_home: PathBuf,
    expected_xdg: PathBuf,
    expected_global: PathBuf,
    expected_system: PathBuf,
    spy_before: usize,
    origin_before: BTreeMap<(String, String, String), Vec<String>>,
    wt_before: BTreeMap<String, String>,
    git_before: BTreeMap<String, String>,
    other_before: BTreeMap<String, String>,
    app_before: BTreeMap<String, String>,
    global_before: Vec<u8>,
    system_before: Vec<u8>,
}

fn verify_q11_get_identity_after_sync(
    fixture: &Isolated11IFixture,
    spy: &Wave11IGitArgvSpy,
    target_repo_dir: &Path,
    other_repo_dir: &Path,
    before: Q11ReadAuditBefore,
    result: &Result<RepoIdentitySnapshot, AppError>,
    label: &str,
) {
    let norm_path =
        |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| strip_windows_verbatim_prefix(p));
    let all_after = spy.read_entries();
    let new_entries = &all_after[before.spy_before..];

    let (truth_name_local, truth_name_eff, truth_name_origin) =
        resolve_independent_config_key_truth(&before.origin_before, "user.name");
    let (truth_email_local, truth_email_eff, truth_email_origin) =
        resolve_independent_config_key_truth(&before.origin_before, "user.email");
    let (truth_gpg_local, truth_gpg_eff, truth_gpg_origin) =
        resolve_independent_config_key_truth(&before.origin_before, "commit.gpgsign");

    if let Ok(ref snap) = result {
        // 1. 构造本次请求预期的严格只读 git config 命令序列
        let local_cfg_exists = target_repo_dir.join(".git").join("config").exists();
        let mut expected_seq: Vec<Vec<&str>> = Vec::new();
        for (key, bool_typed, has_effective) in [
            ("user.name", false, truth_name_eff.is_some()),
            ("user.email", false, truth_email_eff.is_some()),
            ("commit.gpgSign", true, truth_gpg_eff.is_some()),
        ] {
            if local_cfg_exists {
                if bool_typed {
                    expected_seq.push(vec![
                        "--no-optional-locks",
                        "-c",
                        "color.ui=false",
                        "config",
                        "--local",
                        "--type=bool",
                        "--null",
                        "--get-all",
                        "--",
                        key,
                    ]);
                } else {
                    expected_seq.push(vec![
                        "--no-optional-locks",
                        "-c",
                        "color.ui=false",
                        "config",
                        "--local",
                        "--null",
                        "--get-all",
                        "--",
                        key,
                    ]);
                }
            }
            if bool_typed {
                expected_seq.push(vec![
                    "--no-optional-locks",
                    "-c",
                    "color.ui=false",
                    "config",
                    "--type=bool",
                    "--null",
                    "--get-all",
                    "--",
                    key,
                ]);
            } else {
                expected_seq.push(vec![
                    "--no-optional-locks",
                    "-c",
                    "color.ui=false",
                    "config",
                    "--null",
                    "--get-all",
                    "--",
                    key,
                ]);
            }
            if has_effective {
                if bool_typed {
                    expected_seq.push(vec![
                        "--no-optional-locks",
                        "-c",
                        "color.ui=false",
                        "config",
                        "--show-scope",
                        "--type=bool",
                        "--null",
                        "--get-all",
                        "--",
                        key,
                    ]);
                } else {
                    expected_seq.push(vec![
                        "--no-optional-locks",
                        "-c",
                        "color.ui=false",
                        "config",
                        "--show-scope",
                        "--null",
                        "--get-all",
                        "--",
                        key,
                    ]);
                }
            }
        }
        let observed_argvs: Vec<Vec<&str>> = new_entries
            .iter()
            .map(|e| e.argv.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(
            observed_argvs, expected_seq,
            "RES-R1-P1-06 ({label}): observed read git command sequence must exactly match expected read-only sequence"
        );

        // 2. 与独立 `--show-scope --show-origin` 参考查询逐字段核对返回的值与生效来源
        assert_eq!(
            snap.user_name.local_value, truth_name_local,
            "RES-R1-P1-06 ({label}): userName.localValue mismatch vs independent config probe"
        );
        assert_eq!(
            snap.user_name.effective_value, truth_name_eff,
            "RES-R1-P1-06 ({label}): userName.effectiveValue mismatch vs independent config probe"
        );
        assert_eq!(
            snap.user_name.origin, truth_name_origin,
            "RES-R1-P1-06 ({label}): userName.origin mismatch vs independent config probe"
        );
        assert_eq!(
            snap.user_email.local_value, truth_email_local,
            "RES-R1-P1-06 ({label}): userEmail.localValue mismatch vs independent config probe"
        );
        assert_eq!(
            snap.user_email.effective_value, truth_email_eff,
            "RES-R1-P1-06 ({label}): userEmail.effectiveValue mismatch vs independent config probe"
        );
        assert_eq!(
            snap.user_email.origin, truth_email_origin,
            "RES-R1-P1-06 ({label}): userEmail.origin mismatch vs independent config probe"
        );
        let expected_gpg_local = match truth_gpg_local.as_deref() {
            None => GpgSignSetting::Inherit,
            Some(v) if v.eq_ignore_ascii_case("true") => GpgSignSetting::Enabled,
            Some(_) => GpgSignSetting::Disabled,
        };
        let expected_gpg_eff = truth_gpg_eff
            .as_deref()
            .map(|v| v.eq_ignore_ascii_case("true"));
        assert_eq!(
            snap.gpg_sign.local_setting, expected_gpg_local,
            "RES-R1-P1-06 ({label}): gpgSign.localSetting mismatch vs independent config probe"
        );
        assert_eq!(
            snap.gpg_sign.effective_enabled, expected_gpg_eff,
            "RES-R1-P1-06 ({label}): gpgSign.effectiveEnabled mismatch vs independent config probe"
        );
        assert_eq!(
            snap.gpg_sign.origin, truth_gpg_origin,
            "RES-R1-P1-06 ({label}): gpgSign.origin mismatch vs independent config probe"
        );
    }

    let target_git_canon =
        fs::canonicalize(target_repo_dir.join(".git")).expect("canonicalize target .git");
    for entry in new_entries {
        assert_eq!(
            entry.inner_create_no_window,
            current_platform() == PlatformTarget::Windows,
            "11I Q11 read ({label}): git spy inner process must enforce CREATE_NO_WINDOW on Windows"
        );
        let entry_cwd_canon =
            fs::canonicalize(Path::new(&entry.cwd)).unwrap_or_else(|_| PathBuf::from(&entry.cwd));
        assert_eq!(
            entry_cwd_canon, before.target_canon,
            "11I Q11 read ({label}): every read git command must run inside target repo '{}', got '{}'",
            before.target_canon.display(),
            entry.cwd
        );
        assert_eq!(
            entry.optional_locks.as_deref(),
            Some("0"),
            "11I Q11 read ({label}): every read git command must set GIT_OPTIONAL_LOCKS=0: {entry:?}"
        );
        assert_eq!(
            entry.home.as_deref().map(|s| norm_path(Path::new(s))),
            Some(before.expected_home.clone()),
            "RES-R1-P1-06 ({label}): read subprocess HOME must match isolated fixture home: {entry:?}"
        );
        assert_eq!(
            entry
                .userprofile
                .as_deref()
                .map(|s| norm_path(Path::new(s))),
            Some(before.expected_home.clone()),
            "RES-R1-P1-06 ({label}): read subprocess USERPROFILE must match isolated fixture home: {entry:?}"
        );
        assert_eq!(
            entry
                .xdg_config_home
                .as_deref()
                .map(|s| norm_path(Path::new(s))),
            Some(before.expected_xdg.clone()),
            "RES-R1-P1-06 ({label}): read subprocess XDG_CONFIG_HOME must match isolated fixture xdg: {entry:?}"
        );
        assert_eq!(
            entry
                .git_config_global
                .as_deref()
                .map(|s| norm_path(Path::new(s))),
            Some(before.expected_global.clone()),
            "RES-R1-P1-06 ({label}): read subprocess GIT_CONFIG_GLOBAL must match isolated global cfg: {entry:?}"
        );
        assert_eq!(
            entry
                .git_config_system
                .as_deref()
                .map(|s| norm_path(Path::new(s))),
            Some(before.expected_system.clone()),
            "RES-R1-P1-06 ({label}): read subprocess GIT_CONFIG_SYSTEM must match isolated system cfg: {entry:?}"
        );
        assert_eq!(
            entry.git_config_nosystem.as_deref(),
            Some("1"),
            "RES-R1-P1-06 ({label}): read subprocess GIT_CONFIG_NOSYSTEM must be 1: {entry:?}"
        );
        assert_eq!(
            entry
                .git_work_tree
                .as_deref()
                .map(|s| norm_path(Path::new(s))),
            Some(before.target_canon.clone()),
            "RES-R1-P1-06 ({label}): read subprocess GIT_WORK_TREE must bind strictly to target repo: {entry:?}"
        );
        assert_eq!(
            entry.git_dir.as_deref().map(|s| norm_path(Path::new(s))),
            Some(target_git_canon.clone()),
            "RES-R1-P1-06 ({label}): read subprocess GIT_DIR must bind strictly to target repo .git: {entry:?}"
        );
        assert_eq!(
            entry
                .git_common_dir
                .as_deref()
                .map(|s| norm_path(Path::new(s))),
            Some(target_git_canon.clone()),
            "RES-R1-P1-06 ({label}): read subprocess GIT_COMMON_DIR must bind strictly to target repo .git: {entry:?}"
        );
        assert!(
            entry.git_config_count.is_none() && entry.git_config_parameters.is_none(),
            "RES-R1-P1-06 ({label}): read subprocess must not inject hidden GIT_CONFIG_COUNT/PARAMETERS overrides: {entry:?}"
        );
        let config_pos = entry
            .argv
            .iter()
            .position(|a| a == "config")
            .unwrap_or_else(|| {
                panic!(
                    "RES-R1-P1-06 ({label}): expected 'config' subcommand in read argv: {:?}",
                    entry.argv
                )
            });
        let pre_config: Vec<&str> = entry.argv[..config_pos]
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(
            pre_config,
            vec!["--no-optional-locks", "-c", "color.ui=false"],
            "RES-R1-P1-06 ({label}): unexpected pre-config global git options (disallowing -C/extra -c/--git-dir/--work-tree): {:?}",
            entry.argv
        );
        assert!(
            audit_11i_git_config_argv_written_key(&entry.argv, label).is_none(),
            "11I Q11 read ({label}): must never issue git config write: {:?}",
            entry.argv
        );
    }

    assert_eq!(
        fixture.read_origin_config_map(target_repo_dir),
        before.origin_before,
        "11I Q11 read ({label}): config scope/origin map must remain identical after read"
    );
    assert!(diff_manifests(
        &before.wt_before,
        &capture_dir_manifest(target_repo_dir, true)
    )
    .is_empty());
    assert!(diff_manifests(
        &before.git_before,
        &capture_dir_manifest(&target_repo_dir.join(".git"), false)
    )
    .is_empty());
    assert!(
        diff_manifests(
            &before.other_before,
            &capture_dir_manifest(other_repo_dir, false)
        )
        .is_empty(),
        "11I Q11 read ({label}): independent other repo must remain untouched"
    );
    assert!(diff_manifests(
        &before.app_before,
        &capture_dir_manifest(&fixture.active_data_dir, false)
    )
    .is_empty());
    assert_eq!(
        fs::read(&fixture.global_cfg_path).expect("read global after get"),
        before.global_before
    );
    assert_eq!(
        fs::read(&fixture.system_cfg_path).expect("read system after get"),
        before.system_before
    );
}

/// 逐次 Q11 单仓身份读取审计包装器（RES-R1-P1-06 / I-R2-P1-11 & P1-13）：
/// 将跨 `.await` 快照打包入堆且将全部后验审计置于同步函数，确保大型端到端 async 状态机栈帧极小。
async fn q11_audited_get_identity(
    fixture: &Isolated11IFixture,
    spy: &Wave11IGitArgvSpy,
    state: &AppState,
    target_repo_dir: &Path,
    other_repo_dir: &Path,
    req: RepoIdentityRequest,
    label: &str,
) -> Result<RepoIdentitySnapshot, AppError> {
    let norm_path =
        |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| strip_windows_verbatim_prefix(p));
    let before = Box::new(Q11ReadAuditBefore {
        target_canon: fs::canonicalize(target_repo_dir).expect("canonicalize target repo dir"),
        expected_home: norm_path(&fixture.home_dir),
        expected_xdg: norm_path(&fixture.xdg_dir),
        expected_global: norm_path(&fixture.global_cfg_path),
        expected_system: norm_path(&fixture.system_cfg_path),
        spy_before: spy.read_entries().len(),
        origin_before: fixture.read_origin_config_map(target_repo_dir),
        wt_before: capture_dir_manifest(target_repo_dir, true),
        git_before: capture_dir_manifest(&target_repo_dir.join(".git"), false),
        other_before: capture_dir_manifest(other_repo_dir, false),
        app_before: capture_dir_manifest(&fixture.active_data_dir, false),
        global_before: fs::read(&fixture.global_cfg_path).expect("read global before get"),
        system_before: fs::read(&fixture.system_cfg_path).expect("read system before get"),
    });

    let result = Box::pin(commands::repo_get_identity_in_state(state, req)).await;
    verify_q11_get_identity_after_sync(
        fixture,
        spy,
        target_repo_dir,
        other_repo_dir,
        *before,
        &result,
        label,
    );
    result
}

/// 逐次 Q11 单仓身份写入审计包装器（独立审计真实 argv、`--local` 键差集、`--show-scope --show-origin` 来源差集与六项文件清单）
#[allow(clippy::too_many_arguments)]
async fn q11_audited_set_identity(
    fixture: &Isolated11IFixture,
    spy: &Wave11IGitArgvSpy,
    state: &AppState,
    target_repo_dir: &Path,
    other_repo_dir: &Path,
    req: RepoIdentityUpdateRequest,
    label: &str,
) -> Result<RepoIdentityUpdateResponse, AppError> {
    let allowed_keys = expected_non_keep_keys(&req);
    let spy_before = spy.read_entries().len();
    let local_before = fixture.read_local_config_map(target_repo_dir);
    let origin_before = fixture.read_origin_config_map(target_repo_dir);
    let wt_before = capture_dir_manifest(target_repo_dir, true);
    let git_before = capture_dir_manifest(&target_repo_dir.join(".git"), false);
    let other_before = capture_dir_manifest(other_repo_dir, false);
    let app_before = capture_dir_manifest(&fixture.active_data_dir, false);
    let global_before = fs::read(&fixture.global_cfg_path).expect("read global before set");
    let system_before = fs::read(&fixture.system_cfg_path).expect("read system before set");

    let result = commands::repo_set_identity_in_state(state, req).await;

    let all_after = spy.read_entries();
    let new_entries = &all_after[spy_before..];
    let mut written_keys = BTreeSet::new();
    for entry in new_entries {
        if let Some(written) = audit_11i_git_config_argv_written_key(&entry.argv, label) {
            assert!(
                allowed_keys.contains(&written),
                "11I Q11 set ({label}): wrote non-requested key '{written}', allowed={allowed_keys:?}"
            );
            written_keys.insert(written);
        }
    }
    if result.as_ref().is_ok_and(|r| r.all_succeeded) {
        assert_eq!(
            written_keys, allowed_keys,
            "11I Q11 set ({label}): real git config write keys must match requested non-Keep keys"
        );
    }

    let local_after = fixture.read_local_config_map(target_repo_dir);
    let mut changed_local = BTreeSet::new();
    for (k, v) in &local_before {
        if local_after.get(k) != Some(v) {
            changed_local.insert(k.clone());
        }
    }
    for k in local_after.keys() {
        if !local_before.contains_key(k) {
            changed_local.insert(k.clone());
        }
    }
    for k in &changed_local {
        assert!(
            allowed_keys.contains(k),
            "11I Q11 set ({label}): unexpected local config key '{k}' mutated"
        );
    }

    let origin_after = fixture.read_origin_config_map(target_repo_dir);
    let mut all_origins: BTreeSet<&(String, String, String)> = BTreeSet::new();
    all_origins.extend(origin_before.keys());
    all_origins.extend(origin_after.keys());
    for tuple in all_origins {
        if origin_before.get(tuple) != origin_after.get(tuple) {
            assert_eq!(
                tuple.0, "local",
                "11I Q11 origin ({label}): non-local scope changed: {tuple:?}"
            );
            assert!(
                allowed_keys.contains(&tuple.2),
                "11I Q11 origin ({label}): unexpected local key changed: {tuple:?}"
            );
        }
    }

    assert!(
        diff_manifests(&wt_before, &capture_dir_manifest(target_repo_dir, true)).is_empty(),
        "11I Q11 set ({label}): target worktree must remain untouched"
    );
    let expected_only_config: BTreeSet<String> = ["config".to_string()].into_iter().collect();
    assert_eq!(
        diff_manifests(
            &git_before,
            &capture_dir_manifest(&target_repo_dir.join(".git"), false)
        ),
        expected_only_config,
        "11I Q11 set ({label}): target .git diff must contain strictly 'config'"
    );
    assert!(
        diff_manifests(&other_before, &capture_dir_manifest(other_repo_dir, false)).is_empty(),
        "11I Q11 set ({label}): independent other repo must remain 100% untouched"
    );
    assert!(
        diff_manifests(
            &app_before,
            &capture_dir_manifest(&fixture.active_data_dir, false)
        )
        .is_empty(),
        "11I Q11 set ({label}): active_data_dir must remain untouched"
    );
    assert_eq!(
        fs::read(&fixture.global_cfg_path).expect("read global after set"),
        global_before,
        "11I Q11 set ({label}): isolated global gitconfig must remain untouched"
    );
    assert_eq!(
        fs::read(&fixture.system_cfg_path).expect("read system after set"),
        system_before,
        "11I Q11 set ({label}): isolated system gitconfig must remain untouched"
    );
    result
}

/// 校验 `CloneStreamFrame` 完整不变量：非空、合法校验、`operation_id` 精确归属、`seq` 严格连续、唯一终态在末尾
fn assert_clone_stream_invariants(
    frames: &[CloneStreamFrame],
    expected_op_id: &str,
    expected_terminal: CloneTerminalKind,
) {
    assert!(
        !frames.is_empty(),
        "clone stream '{expected_op_id}' must emit at least one frame"
    );
    for (idx, frame) in frames.iter().enumerate() {
        validate_clone_stream_frame(frame).unwrap_or_else(|e| {
            panic!("invalid clone frame at index {idx} for '{expected_op_id}': {e:?}")
        });
        let (op_id, seq, is_terminal) = match frame {
            CloneStreamFrame::Progress {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, false),
            CloneStreamFrame::Completed {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, true),
            CloneStreamFrame::Failed {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, true),
            CloneStreamFrame::Cancelled {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, true),
        };
        assert_eq!(op_id, expected_op_id, "clone frame op_id mismatch");
        assert_eq!(
            seq,
            (idx as u64) + 1,
            "clone frame seq must be strictly consecutive starting at 1"
        );
        if idx + 1 < frames.len() {
            assert!(
                !is_terminal,
                "clone terminal frame must only appear at the very end (idx={idx}, len={})",
                frames.len()
            );
        } else {
            let matches_terminal = matches!(
                (frame, expected_terminal),
                (
                    CloneStreamFrame::Completed { .. },
                    CloneTerminalKind::Completed
                ) | (CloneStreamFrame::Failed { .. }, CloneTerminalKind::Failed)
                    | (
                        CloneStreamFrame::Cancelled { .. },
                        CloneTerminalKind::Cancelled
                    )
            );
            assert!(
                matches_terminal,
                "clone final frame must match {expected_terminal:?}, got {frame:?}"
            );
        }
    }
}

/// 校验 `SyncStreamFrame` 完整不变量：非空、合法校验、`operation_id` 精确归属、`seq` 严格连续、唯一终态在末尾
fn assert_sync_stream_invariants(
    frames: &[SyncStreamFrame],
    expected_op_id: &str,
    expected_terminal: &str,
) {
    assert!(
        !frames.is_empty(),
        "sync stream '{expected_op_id}' must emit at least one frame"
    );
    for (idx, frame) in frames.iter().enumerate() {
        validate_sync_stream_frame(frame).unwrap_or_else(|e| {
            panic!("invalid sync frame at index {idx} for '{expected_op_id}': {e:?}")
        });
        let (op_id, seq, terminal_tag) = match frame {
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
            SyncStreamFrame::Cancelled {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, Some("cancelled")),
        };
        assert_eq!(op_id, expected_op_id, "sync frame op_id mismatch");
        assert_eq!(
            seq,
            (idx as u64) + 1,
            "sync frame seq must be strictly consecutive starting at 1"
        );
        if idx + 1 < frames.len() {
            assert!(
                terminal_tag.is_none(),
                "sync terminal frame must only appear at the end (idx={idx}, len={})",
                frames.len()
            );
        } else {
            assert_eq!(
                terminal_tag,
                Some(expected_terminal),
                "sync final frame must match '{expected_terminal}', got {frame:?}"
            );
        }
    }
}

/// 查找可用的 Python 3 可执行文件（用于跨平台限速包装器、GPG/Askpass/SSH 受控替身）
fn resolve_python3(env_state: &EnvFixState) -> PathBuf {
    let candidates: &[&str] = match current_platform() {
        PlatformTarget::Windows => &["python.exe", "python3.exe"],
        PlatformTarget::MacOs | PlatformTarget::Linux => &["python3", "python"],
    };
    for dir in std::env::split_paths(&env_state.merged_path_env()) {
        for name in candidates {
            let p = dir.join(name);
            if is_executable_file(&p) {
                return p;
            }
        }
    }
    panic!("python3 executable is required for wave_11i_integration tests");
}

fn sh_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\"'\"'"))
}

const SLOW_UPLOAD_PACK_PY: &str = r#"import json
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

cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "slow_cfg.json")
with open(cfg_path, "r", encoding="utf-8") as cfg_file:
    cfg = json.load(cfg_file)

child_env = os.environ.copy()
for k, v in cfg.get("env", {}).items():
    child_env[k] = v

popen_kwargs = {
    "stdin": subprocess.PIPE,
    "stdout": subprocess.PIPE,
    "cwd": cfg["cwd"],
    "env": child_env,
}
create_no_window = getattr(subprocess, "CREATE_NO_WINDOW", 0)
if create_no_window:
    popen_kwargs["creationflags"] = create_no_window

proc = subprocess.Popen(
    [cfg["gitBin"], "upload-pack", *sys.argv[1:]],
    **popen_kwargs,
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
chunk_size = max(256, int(cfg.get("chunkSize", 1024)))
delay_sec = max(0.0, float(cfg.get("delayMs", 35)) / 1000.0)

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
    if proc.poll() is None:
        cleanup_child()
    if exit_code == 0:
        exit_code = proc.wait()

sys.exit(exit_code)
"#;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SlowUploadPackPids {
    wrapper_pid: u32,
    upload_pack_pid: u32,
}

fn write_slow_upload_pack_wrapper(
    ctrl_dir: &Path,
    env_state: &EnvFixState,
    pid_marker: &Path,
    env_overrides: &[(OsString, OsString)],
) -> String {
    fs::create_dir_all(ctrl_dir).expect("create slow upload-pack dir");
    let py = resolve_python3(env_state);
    let git_bin = strip_windows_verbatim_prefix(Path::new(&env_state.resolve_git_program(None)))
        .to_string_lossy()
        .into_owned();
    let script_path = ctrl_dir.join("slow_upload_pack.py");
    fs::write(&script_path, SLOW_UPLOAD_PACK_PY.as_bytes()).expect("write slow_upload_pack.py");
    let env_map: BTreeMap<String, String> = env_overrides
        .iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    fs::write(
        ctrl_dir.join("slow_cfg.json"),
        serde_json::to_vec_pretty(&json!({
            "gitBin": git_bin,
            "chunkSize": 1024,
            "delayMs": 35,
            "cwd": strip_windows_verbatim_prefix(ctrl_dir).to_string_lossy().into_owned(),
            "env": env_map,
            "pidMarkerPath": strip_windows_verbatim_prefix(pid_marker).to_string_lossy().into_owned(),
        }))
        .expect("serialize slow_cfg.json"),
    )
    .expect("write slow_cfg.json");

    let py_git = normalize_os_path(
        &strip_windows_verbatim_prefix(&py).to_string_lossy(),
        current_platform(),
    )
    .git_path;
    let script_git = normalize_os_path(
        &strip_windows_verbatim_prefix(&script_path).to_string_lossy(),
        current_platform(),
    )
    .git_path;
    format!(
        "{} {}",
        sh_single_quote(&py_git),
        sh_single_quote(&script_git)
    )
}

const ISO_GPG_PY: &str = r#"import hashlib, json, os, sys
cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "gpg_cfg.json")
with open(cfg_path, "r", encoding="utf-8") as f:
    cfg = json.load(f)
argv = sys.argv[1:]
with open(cfg["callsLogPath"], "a", encoding="utf-8") as lf:
    lf.write(json.dumps(argv) + "\n")
status_fd = 2
i = 0
while i < len(argv):
    if argv[i].startswith("--status-fd="):
        status_fd = int(argv[i].split("=", 1)[1])
    elif argv[i] == "--status-fd" and i + 1 < len(argv):
        status_fd = int(argv[i + 1])
        i += 1
    i += 1
def status(s):
    os.write(status_fd, s.encode("utf-8"))
payload = sys.stdin.buffer.read()
digest = hashlib.sha256(payload).hexdigest()
key_id = cfg["keyId"]
fp = cfg["fingerprint"]
if "--verify" in argv:
    idx = argv.index("--verify")
    sig_path = next((a for a in argv[idx + 1:] if a != "-" and not a.startswith("-")), None)
    if not sig_path or not os.path.isfile(sig_path):
        status(f"[GNUPG:] ERRSIG {key_id} 1 8 00 1720000000 9\n")
        sys.exit(1)
    sig_text = open(sig_path, "r", encoding="utf-8").read()
    if f"SHA256={digest}" in sig_text and f"KEY={key_id}" in sig_text:
        status(
            "[GNUPG:] NEWSIG\n"
            f"[GNUPG:] GOODSIG {key_id} Turret 11I Signer <11i@turret.local>\n"
            f"[GNUPG:] VALIDSIG {fp} 2026-12-23 1720000000 0 4 0 1 8 00 {fp}\n"
            "[GNUPG:] TRUST_ULTIMATE 0 pgp\n"
        )
        sys.exit(0)
    status(f"[GNUPG:] BADSIG {key_id} Turret 11I Signer <11i@turret.local>\n")
    sys.exit(1)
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
    status(f"[GNUPG:] INV_SGNR 0 {requested_key or ''}\n[GNUPG:] FAILURE sign 1\n")
    sys.stderr.write(f"gpg: skipped \"{requested_key}\": key does not match expected \"{key_id}\"\n")
    sys.stderr.flush()
    sys.exit(2)
sys.stdout.write(f"-----BEGIN PGP SIGNATURE-----\n\nSHA256={digest}\nKEY={key_id}\n-----END PGP SIGNATURE-----\n")
sys.stdout.flush()
status(f"[GNUPG:] BEGIN_SIGNING H8\n[GNUPG:] SIG_CREATED D 1 8 00 1720000000 {fp}\n")
sys.exit(0)
"#;

struct Isolated11IGpgDouble {
    _dir: ExclusiveTempDir,
    wrapper_path: PathBuf,
    calls_log_path: PathBuf,
}

impl Isolated11IGpgDouble {
    fn create(key_id: &str) -> Self {
        let dir = ExclusiveTempDir::new_or_panic("turret-11i-gpg");
        let py = resolve_python3(&EnvFixState::new());
        let py_script = dir.path().join("iso_gpg.py");
        let calls_log_path = dir.path().join("gpg_calls.log");
        fs::write(&py_script, ISO_GPG_PY.as_bytes()).expect("write iso_gpg.py");
        fs::write(
            dir.path().join("gpg_cfg.json"),
            serde_json::to_vec_pretty(&json!({
                "keyId": key_id,
                "fingerprint": "1111222233334444555566667777888899990000",
                "callsLogPath": strip_windows_verbatim_prefix(&calls_log_path).to_string_lossy().into_owned(),
            }))
            .expect("serialize gpg_cfg.json"),
        )
        .expect("write gpg_cfg.json");

        let wrapper_path = match current_platform() {
            PlatformTarget::Windows => {
                let p = dir.path().join("iso_gpg.cmd");
                let content = format!(
                    "@echo off\r\n\"{}\" -u \"{}\" %*\r\n",
                    strip_windows_verbatim_prefix(&py).display(),
                    strip_windows_verbatim_prefix(&py_script).display()
                );
                fs::write(&p, content.as_bytes()).expect("write iso_gpg.cmd");
                p
            }
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let p = dir.path().join("iso_gpg.sh");
                let content = format!(
                    "#!/bin/sh\nexec {} -u {} \"$@\"\n",
                    sh_single_quote(&py.to_string_lossy()),
                    sh_single_quote(&py_script.to_string_lossy())
                );
                fs::write(&p, content.as_bytes()).expect("write iso_gpg.sh");
                set_executable_permissions(&p).expect("chmod iso_gpg.sh");
                p
            }
        };
        Self {
            _dir: dir,
            wrapper_path,
            calls_log_path,
        }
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

/// 跨平台受控 SSH 传输替身脚本（零平台 `#[cfg]`）：
/// - 记录每次真实调用的 `argv` 与 `pid`；
/// - `interactive_fetch` 模式：检测到 `BatchMode=yes` 时模拟非交互拒签退出 255；前台模式输出 passphrase 提示触发 `AuthWaiting` 并桥接本地真实 `git upload-pack` 完成拉取；
/// - `hang_at_auth_for_cancel` 模式：写入 PID 并输出 passphrase 提示后阻塞，供取消动作验证整树退出。
const FAKE_SSH_11I_PY: &str = r#"import json
import os
import signal
import subprocess
import sys
import time

try:
    import msvcrt
    msvcrt.setmode(sys.stdin.fileno(), os.O_BINARY)
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
except (ImportError, AttributeError, OSError):
    pass

cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ssh_cfg.json")
with open(cfg_path, "r", encoding="utf-8") as fh:
    cfg = json.load(fh)

argv = sys.argv[1:]
if "-G" in argv:
    sys.exit(0)
with open(cfg["callsLogPath"], "a", encoding="utf-8") as lf:
    lf.write(json.dumps({"argv": argv, "pid": os.getpid()}) + "\n")
    lf.flush()

has_batch_mode = any("batchmode=yes" in a.lower() for a in argv)
mode = cfg.get("mode", "interactive_fetch")

if mode == "hang_at_auth_for_cancel":
    pid_path = cfg["pidMarkerPath"]
    tmp_path = pid_path + ".tmp"
    with open(tmp_path, "w", encoding="utf-8") as pf:
        json.dump({"pid": os.getpid()}, pf)
        pf.flush()
        os.fsync(pf.fileno())
    os.replace(tmp_path, pid_path)
    sys.stderr.write("Enter passphrase for key '/isolated/turret_11i_id_ed25519': \n")
    sys.stderr.flush()

    def _exit_sig(_s, _f):
        os._exit(143)

    for sig_name in ("SIGTERM", "SIGINT"):
        sig = getattr(signal, sig_name, None)
        if sig is not None:
            try:
                signal.signal(sig, _exit_sig)
            except (OSError, ValueError):
                pass
    while True:
        time.sleep(0.05)

if has_batch_mode:
    sys.stderr.write("Permission denied (publickey,keyboard-interactive).\n")
    sys.stderr.flush()
    sys.exit(255)

sys.stderr.write("Enter passphrase for key '/isolated/turret_11i_id_ed25519': \n")
sys.stderr.flush()

child_env = os.environ.copy()
for k, v in cfg.get("env", {}).items():
    child_env[k] = v

run_kwargs = {
    "cwd": cfg["cwd"],
    "env": child_env,
}
create_no_window = getattr(subprocess, "CREATE_NO_WINDOW", 0)
if create_no_window:
    run_kwargs["creationflags"] = create_no_window

proc = subprocess.run([cfg["gitBin"], "upload-pack", cfg["bareRepoPath"]], **run_kwargs)
sys.exit(proc.returncode)
"#;

#[derive(Debug, Deserialize)]
struct FakeSshCallRecord {
    argv: Vec<String>,
    #[allow(dead_code)]
    pid: u32,
}

#[derive(Debug, Deserialize)]
struct FakeSshHangPid {
    pid: u32,
}

fn count_clone_tmp_dirs(parent: &Path) -> usize {
    fs::read_dir(parent)
        .expect("read parent dir for clone tmp count")
        .map(|res| res.expect("read parent entry for clone tmp count"))
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(".turret-clone-tmp-"))
        })
        .count()
}

fn encode_base64_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 轻量本地 Basic Auth Git Smart HTTP 服务器（经统一平台进程策略执行 `git upload-pack`，仅用于 11I 前台 Askpass 认证验收）
struct LocalAuthGitHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LocalAuthGitHttpServer {
    fn start(
        bare_dir: PathBuf,
        env_overrides: Vec<(OsString, OsString)>,
        user: &str,
        pass: &str,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 11I auth http server");
        let addr = listener.local_addr().expect("resolve local addr");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let expected_auth = format!(
            "Basic {}",
            encode_base64_standard(format!("{user}:{pass}").as_bytes())
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                        handle_smart_http_conn(stream, &bare_dir, &env_overrides, &expected_auth);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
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

    fn url(&self) -> String {
        format!("http://{}/repo.git", self.addr)
    }
}

impl Drop for LocalAuthGitHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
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
    }
}

fn read_exact_buf(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    len: usize,
) -> std::io::Result<Vec<u8>> {
    while buf.len() < len {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::new(ErrorKind::UnexpectedEof, "eof"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf.drain(..len).collect())
}

fn build_http_upload_pack_cmd(
    bare_dir: &Path,
    env_overrides: &[(OsString, OsString)],
    args: &[&str],
) -> Command {
    let spec = build_git_command_spec(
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
        cwd: Some(bare_dir.to_path_buf()),
        policy: spec.policy,
    };
    let mut cmd = build_std_command_os(&os_spec);
    // I-R2-P2-03：保留平台策略已注入的后台安全变量，不再重复调用 `strip_inherited_git_env`
    for (k, v) in env_overrides {
        cmd.env(k, v);
    }
    cmd.env("LC_ALL", "C").env("LANG", "C");
    cmd
}

fn handle_smart_http_conn(
    mut stream: TcpStream,
    bare_dir: &Path,
    env_overrides: &[(OsString, OsString)],
    expected_auth: &str,
) {
    let mut buf = Vec::new();
    let Ok(Some(request_line)) = read_http_line(&mut stream, &mut buf) else {
        return;
    };
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0].to_string();
    let target = parts[1].to_string();

    let mut headers = BTreeMap::<String, String>::new();
    while let Ok(Some(line)) = read_http_line(&mut stream, &mut buf) {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if headers.get("authorization").map(String::as_str) != Some(expected_auth) {
        let resp = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"Turret-11I\"\r\nContent-Length: 12\r\nConnection: close\r\n\r\nUnauthorized";
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        let mut decoded = Vec::new();
        while let Ok(Some(sz_line)) = read_http_line(&mut stream, &mut buf) {
            let sz_hex = sz_line.split(';').next().unwrap_or("").trim();
            let Ok(sz) = usize::from_str_radix(sz_hex, 16) else {
                break;
            };
            if sz == 0 {
                let _ = read_http_line(&mut stream, &mut buf);
                break;
            }
            if let Ok(part) = read_exact_buf(&mut stream, &mut buf, sz) {
                decoded.extend_from_slice(&part);
            }
            let _ = read_http_line(&mut stream, &mut buf);
        }
        decoded
    } else if let Some(len_str) = headers.get("content-length") {
        let len = len_str.parse::<usize>().unwrap_or(0);
        read_exact_buf(&mut stream, &mut buf, len).unwrap_or_default()
    } else {
        Vec::new()
    };

    let bare_str = strip_windows_verbatim_prefix(bare_dir)
        .to_string_lossy()
        .into_owned();

    if method == "GET" && target.contains("service=git-upload-pack") {
        let mut cmd = build_http_upload_pack_cmd(
            bare_dir,
            env_overrides,
            &[
                "upload-pack",
                "--stateless-rpc",
                "--advertise-refs",
                &bare_str,
            ],
        );
        let out = cmd.output().expect("run upload-pack --advertise-refs");
        let header_pkt = b"001e# service=git-upload-pack\n0000";
        let mut resp_body = Vec::with_capacity(header_pkt.len() + out.stdout.len());
        resp_body.extend_from_slice(header_pkt);
        resp_body.extend_from_slice(&out.stdout);
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-git-upload-pack-advertisement\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            resp_body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&resp_body);
    } else if method == "POST" && target.ends_with("/git-upload-pack") {
        let mut cmd = build_http_upload_pack_cmd(
            bare_dir,
            env_overrides,
            &["upload-pack", "--stateless-rpc", &bare_str],
        );
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Ok(mut child) = cmd.spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&body);
            }
            if let Ok(out) = child.wait_with_output() {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-git-upload-pack-result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    out.stdout.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&out.stdout);
            }
        }
    } else {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
}

/// 在已配置隔离环境和固定时间戳的源工作区中初始化包含 `main`（及可选 `feat/browse-only`）的真实 bare 远端
fn create_seeded_bare_remote(
    fixture: &Isolated11IFixture,
    name: &str,
    include_browse_branch: bool,
) -> (PathBuf, PathBuf, String) {
    let bare_dir = fixture.root.join(format!("{name}.git"));
    let seed_dir = fixture.root.join(format!("{name}-seed"));
    fs::create_dir_all(&bare_dir).expect("create bare dir");
    fs::create_dir_all(&seed_dir).expect("create seed dir");

    fixture.run_git_ok(
        &bare_dir,
        &["init", "--bare", "--template=", "-b", "main"],
        false,
    );
    fixture.run_git_ok(&seed_dir, &["init", "--template=", "-b", "main"], false);
    fixture.run_git_ok(
        &seed_dir,
        &["config", "--local", "user.name", "Seed Bot"],
        false,
    );
    fixture.run_git_ok(
        &seed_dir,
        &["config", "--local", "user.email", "seed@turret.local"],
        false,
    );
    fixture.run_git_ok(
        &seed_dir,
        &["config", "--local", "commit.gpgsign", "false"],
        false,
    );

    fs::write(seed_dir.join("README.md"), format!("# {name}\n")).expect("write seed README");
    fs::write(
        seed_dir.join("shared.txt"),
        b"line-1\nbase-content\nline-3\n",
    )
    .expect("write seed shared.txt");
    fixture.run_git_ok(&seed_dir, &["add", "."], false);
    fixture.run_git_ok(
        &seed_dir,
        &["commit", "-m", "chore: seed initial commit"],
        false,
    );

    let bare_url = path_to_file_url(&bare_dir);
    fixture.run_git_ok(&seed_dir, &["remote", "add", "origin", &bare_url], false);
    fixture.run_git_ok(&seed_dir, &["push", "-u", "origin", "main"], false);

    if include_browse_branch {
        fixture.run_git_ok(&seed_dir, &["checkout", "-b", "feat/browse-only"], false);
        fs::write(seed_dir.join("browse_only.txt"), b"only on browse branch\n")
            .expect("write browse_only.txt");
        fixture.run_git_ok(&seed_dir, &["add", "browse_only.txt"], false);
        fixture.run_git_ok(
            &seed_dir,
            &["commit", "-m", "feat(browse): non-HEAD branch commit"],
            false,
        );
        fixture.run_git_ok(
            &seed_dir,
            &["push", "-u", "origin", "feat/browse-only"],
            false,
        );
        fixture.run_git_ok(&seed_dir, &["checkout", "main"], false);
    }

    (bare_dir, seed_dir, bare_url)
}

// ============================================================================
// 11I 端到端主干全链路测试（覆盖 11I 要求项 1、2、3、4 及逐次 Q11 六项隔离）
// ============================================================================

#[test]
fn wave_11i_e2e_clone_interrupt_then_complete_dual_identity_branch_amend_publish_and_pull_workflows(
) {
    let gpg_double = Isolated11IGpgDouble::create("TURRET11IGPGKEY");
    let global_cfg_content = format!(
        "[user]\n\tname = Global 11I Default\n\temail = global-11i@turret.example\n\tsigningkey = TURRET11IGPGKEY\n[gpg]\n\tprogram = {}\n[commit]\n\tgpgsign = false\n[tag]\n\tgpgsign = false\n",
        gpg_double.git_program_path()
    );
    let fixture = Isolated11IFixture::new("main-e2e", &global_cfg_content);
    let iso_envs = fixture.git_env_overrides();
    let argv_spy = Wave11IGitArgvSpy::create();
    let global_bytes_initial = fs::read(&fixture.global_cfg_path).expect("read global cfg");
    let system_bytes_initial = fs::read(&fixture.system_cfg_path).expect("read system cfg");

    let (bare_a, _seed_a, bare_a_url) = create_seeded_bare_remote(&fixture, "remote-a", true);
    let (_bare_b, _seed_b, bare_b_url) = create_seeded_bare_remote(&fixture, "remote-b", false);
    // 准备限速克隆专用源仓（含可观测多块数据保证稳定进入未完成 Receiving 进度流）
    let slow_source = SlowTransportFixture::new("11i-slow-clone");

    let clones_root = fixture.root.join("clones");
    fs::create_dir_all(&clones_root).expect("create clones root");

    let tracked_repo_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let tracked_op_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let record_op = |op_id: &str| {
        tracked_op_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(op_id.to_string());
    };

    let rt = build_rt();
    rt.block_on(async {
        let state = AppState::with_env_and_data_dir(argv_spy.env_state(), &fixture.active_data_dir);
        state.set_git_env_overrides(iso_envs.clone());

        // ------------------------------------------------------------------
        // 阶段 1：Bookmarks 保护已有路径 + 经正式命令层限速 Clone 中断清树无假书签
        //         + 同源原路径完整重克 -> 开窗 -> 登记进 Wave-11I 文件夹 -> 重启恢复验证
        // ------------------------------------------------------------------
        let bm_folder_snap = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::CreateFolder {
                name: "Wave-11I".to_string(),
                parent_id: None,
            },
        )
        .await
        .expect("create Wave-11I bookmark folder");
        let folder_id = bm_folder_snap.folders[0].id.clone();

        // 1a. 已有非空目录保护：克隆拒绝且原有文件内容 100% 不受损
        let existing_dir = clones_root.join("existing-user-project");
        fs::create_dir_all(&existing_dir).expect("create existing dir");
        let existing_sentinel = existing_dir.join("precious.txt");
        let sentinel_bytes = b"USER_EXISTING_CONTENT_11I\n";
        fs::write(&existing_sentinel, sentinel_bytes).expect("write sentinel");

        let existing_err = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: slow_source.remote_url(),
                target_path: existing_dir.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11i-existing-guard".to_string(),
            },
            |_frame| {},
        )
        .await
        .expect_err("clone into existing non-empty directory must fail");
        assert_eq!(existing_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fs::read(&existing_sentinel).expect("sentinel intact"),
            sentinel_bytes
        );

        // 1b. 经正式命令层执行真实限速本地 Clone 并在未完成 Receiving 阶段中断传输
        let env_slow = EnvFixState::new();
        let pid_marker = fixture.root.join("slow_11i_pids.json");
        let slow_upload_pack = write_slow_upload_pack_wrapper(
            &fixture.root.join("slow-ctrl"),
            &env_slow,
            &pid_marker,
            &iso_envs,
        );
        let slow_target = clones_root.join("same-source-slow-target");
        let cancel_op_id = "op-11i-slow-cancel".to_string();
        record_op(&cancel_op_id);
        let recv_frames: Arc<Mutex<Vec<CloneStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let recv_frames_cb = Arc::clone(&recv_frames);
        let saw_incomplete_receiving = Arc::new(AtomicBool::new(false));
        let saw_incomplete_receiving_cb = Arc::clone(&saw_incomplete_receiving);
        let notify = Arc::new(tokio::sync::Notify::new());
        let notify_cb = Arc::clone(&notify);
        let state_for_cancel = state.clone();

        let cancel_req = CloneRepoRequest {
            remote_url: slow_source.remote_url(),
            target_path: slow_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: cancel_op_id.clone(),
        };
        let cancel_hooks = CloneTestHooks {
            env_state: Some(env_slow),
            extra_clone_args: vec![
                OsString::from("--no-local"),
                OsString::from(format!("--upload-pack={slow_upload_pack}")),
            ],
            extra_envs: iso_envs.clone(),
            ..Default::default()
        };

        let cancel_task = tokio::spawn(async move {
            commands::repo_clone_with_test_hooks_in_state(
                &state_for_cancel,
                cancel_req,
                move |frame| {
                    // 严格收紧取消时机：必须在未完成 Receiving 传输中（percent < 100 且 0 < received < total）
                    let is_incomplete_recv = matches!(
                        frame,
                        CloneStreamFrame::Progress {
                            phase: ClonePhase::Receiving,
                            percent: Some(p),
                            received: Some(r),
                            total: Some(t),
                            ..
                        } if p < 100 && t > 0 && r > 0 && r < t
                    );
                    recv_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                    if is_incomplete_recv
                        && !saw_incomplete_receiving_cb.swap(true, Ordering::SeqCst)
                    {
                        notify_cb.notify_one();
                    }
                },
                cancel_hooks,
            )
            .await
        });

        if !saw_incomplete_receiving.load(Ordering::SeqCst) {
            tokio::time::timeout(Duration::from_secs(15), notify.notified())
                .await
                .expect("timed out waiting for incomplete Receiving progress frame in 11I");
        }
        let cancel_ack = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: cancel_op_id.clone(),
        })
        .await
        .expect("cancel slow clone during incomplete Receiving");
        assert!(cancel_ack.accepted && !cancel_ack.already_terminal);
        assert_eq!(cancel_ack.cleanup_status, CloneCleanupStatus::Cleaned);

        let cancelled_resp = cancel_task
            .await
            .expect("join cancelled clone task")
            .expect("cancelled clone returns Cancelled response");
        assert_eq!(cancelled_resp.terminal_kind, CloneTerminalKind::Cancelled);
        assert!(cancelled_resp.repo_id.is_none());
        assert!(!slow_target.exists());
        assert_eq!(count_clone_tmp_dirs(&clones_root), 0);

        let captured_cancel_frames = recv_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_clone_stream_invariants(
            &captured_cancel_frames,
            &cancel_op_id,
            CloneTerminalKind::Cancelled,
        );

        let pids: SlowUploadPackPids =
            serde_json::from_slice(&fs::read(&pid_marker).expect("read slow pid marker"))
                .expect("parse slow pid marker");
        let reap_deadline = Instant::now() + Duration::from_secs(2);
        while (is_process_alive(pids.wrapper_pid) || is_process_alive(pids.upload_pack_pid))
            && Instant::now() < reap_deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!is_process_alive(pids.wrapper_pid));
        assert!(!is_process_alive(pids.upload_pack_pid));

        let bm_after_cancel = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks after cancel");
        assert!(bm_after_cancel.bookmarks.is_empty());
        assert!(bm_after_cancel.recents.is_empty());
        assert!(state.repo_manager.list_open_repo_ids().is_empty());

        // 1c. 对同一个 slow_source 原目标路径完整重克 -> 校验流不变量、原生 HEAD、唯一 recent、开窗、分组登记与重启持久化
        let complete_slow_op_id = "op-11i-slow-complete".to_string();
        record_op(&complete_slow_op_id);
        let slow_complete_frames: Arc<Mutex<Vec<CloneStreamFrame>>> =
            Arc::new(Mutex::new(Vec::new()));
        let slow_complete_frames_cb = Arc::clone(&slow_complete_frames);
        let slow_complete = commands::repo_clone_with_test_hooks_in_state(
            &state,
            CloneRepoRequest {
                remote_url: slow_source.remote_url(),
                target_path: slow_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: complete_slow_op_id.clone(),
            },
            move |frame| {
                slow_complete_frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
            CloneTestHooks {
                extra_clone_args: vec![OsString::from("--no-local")],
                extra_envs: iso_envs.clone(),
                ..Default::default()
            },
        )
        .await
        .expect("full re-clone of same slow source to same target path must succeed");
        assert_eq!(slow_complete.terminal_kind, CloneTerminalKind::Completed);
        let slow_repo_id = slow_complete
            .repo_id
            .clone()
            .expect("completed same-source clone must return repo_id");
        tracked_repo_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(slow_repo_id.clone());
        assert!(slow_target.join(".git").is_dir());
        assert_eq!(count_clone_tmp_dirs(&clones_root), 0);

        let captured_slow_complete = slow_complete_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_clone_stream_invariants(
            &captured_slow_complete,
            &complete_slow_op_id,
            CloneTerminalKind::Completed,
        );
        assert!(
            captured_slow_complete.iter().any(|f| matches!(
                f,
                CloneStreamFrame::Progress {
                    phase: ClonePhase::Receiving,
                    ..
                }
            )),
            "completed re-clone stream must include Receiving progress"
        );
        assert_eq!(
            fixture.run_git_ok(&slow_target, &["rev-parse", "HEAD"], true),
            slow_source.remote_head_oid(),
            "same-source re-clone HEAD must match slow_source remote HEAD OID"
        );

        let bm_before_register = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks right after same-source re-clone");
        assert_eq!(
            bm_before_register.recents.len(),
            1,
            "same-source completed clone must produce exactly 1 recent entry"
        );
        assert_eq!(
            fs::canonicalize(&bm_before_register.recents[0].worktree_path)
                .expect("canonicalize recent path"),
            fs::canonicalize(&slow_target).expect("canonicalize slow_target")
        );

        // 使用纯净 request_id 打开同源重克仓窗口，并登记进 Wave-11I 分组
        let focus_slow = focus_or_open_repo_in_state_with_window_creator(
            &state,
            WindowFocusRequest {
                path: slow_target.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-11i-slow".to_string()),
                request_id: "clone-open-slow".to_string(),
            },
            |_, _| async { Ok(()) },
        )
        .await
        .expect("open window for same-source completed clone");
        assert_eq!(focus_slow.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(focus_slow.repo_id, slow_repo_id);
        assert_eq!(focus_slow.window_label, "win-11i-slow");

        let bm_slow_registered = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::AddBookmark {
                name: "Same Source Slow Repo".to_string(),
                worktree_path: slow_target.to_string_lossy().into_owned(),
                folder_id: Some(folder_id.clone()),
            },
        )
        .await
        .expect("register same-source re-cloned repo into Wave-11I folder");
        assert_eq!(bm_slow_registered.bookmarks.len(), 1);
        assert_eq!(
            bm_slow_registered.bookmarks[0].folder_id.as_deref(),
            Some(folder_id.as_str())
        );

        // 模拟应用重启：新建独立 AppState 核对文件夹、同源重克书签与唯一 recent 完整持久化恢复
        let restarted_state = AppState::with_data_dir(&fixture.active_data_dir);
        restarted_state.set_git_env_overrides(iso_envs.clone());
        let persisted_bm = commands::bookmarks_list_in_state(&restarted_state)
            .await
            .expect("reload bookmarks from persisted active_data_dir");
        assert_eq!(persisted_bm.folders.len(), 1);
        assert_eq!(persisted_bm.folders[0].id, folder_id);
        assert_eq!(persisted_bm.folders[0].name, "Wave-11I");
        assert_eq!(persisted_bm.bookmarks.len(), 1);
        assert_eq!(
            persisted_bm.bookmarks[0].folder_id.as_deref(),
            Some(folder_id.as_str())
        );
        assert_eq!(
            fs::canonicalize(&persisted_bm.bookmarks[0].worktree_path)
                .expect("canonicalize persisted bookmark path"),
            fs::canonicalize(&slow_target).expect("canonicalize slow_target")
        );
        assert_eq!(persisted_bm.recents.len(), 1);
        assert_eq!(
            fs::canonicalize(&persisted_bm.recents[0].worktree_path)
                .expect("canonicalize persisted recent path"),
            fs::canonicalize(&slow_target).expect("canonicalize slow_target")
        );

        let _ = commands::repo_close_in_state(&state, slow_repo_id).await;

        // ------------------------------------------------------------------
        // 阶段 2：克隆并真正并发打开两独立仓 -> 逐次 Q11 六项审计设置不同单仓身份 -> 并发提交与作者/签名核验
        // ------------------------------------------------------------------
        let repo_a_dir = clones_root.join("repo-a");
        let repo_b_dir = clones_root.join("repo-b");
        let clone_a = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: bare_a_url.clone(),
                target_path: repo_a_dir.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11i-clone-a".to_string(),
            },
            |_frame| {},
        )
        .await
        .expect("clone repo A");
        assert_eq!(clone_a.terminal_kind, CloneTerminalKind::Completed);
        let repo_a_id = clone_a.repo_id.clone().expect("repo A id");
        tracked_repo_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(repo_a_id.clone());

        let clone_b = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: bare_b_url.clone(),
                target_path: repo_b_dir.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11i-clone-b".to_string(),
            },
            |_frame| {},
        )
        .await
        .expect("clone repo B");
        assert_eq!(clone_b.terminal_kind, CloneTerminalKind::Completed);
        let repo_b_id = clone_b.repo_id.clone().expect("repo B id");
        tracked_repo_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(repo_b_id.clone());
        assert_ne!(repo_a_id, repo_b_id);

        // 通过带超时与对端失败传播的 BoundedPairBarrier 强制证明 repo-a / repo-b 两个独立开窗请求真实重叠（纯净 request_id，I-R2-P2-02）
        let open_barrier = BoundedPairBarrier::new("stage2-dual-open", Duration::from_secs(15));
        let in_flight_opens = Arc::new(AtomicUsize::new(0));
        let max_concurrent_opens = Arc::new(AtomicUsize::new(0));

        let spawn_concurrent_open =
            |st: AppState,
             path: PathBuf,
             label: &'static str,
             req_id: &'static str,
             barrier: Arc<BoundedPairBarrier>,
             in_flight: Arc<AtomicUsize>,
             max_conc: Arc<AtomicUsize>| {
                tokio::spawn(async move {
                    let mut guard = BarrierAbortGuard::new(Arc::clone(&barrier));
                    let res = focus_or_open_repo_in_state_with_window_creator(
                        &st,
                        WindowFocusRequest {
                            path: path.to_string_lossy().into_owned(),
                            preferred_window_label: Some(label.to_string()),
                            request_id: req_id.to_string(),
                        },
                        move |_, _| {
                            let b = Arc::clone(&barrier);
                            let cur = Arc::clone(&in_flight);
                            let max_c = Arc::clone(&max_conc);
                            async move {
                                let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
                                max_c.fetch_max(now, Ordering::SeqCst);
                                b.wait().await.map_err(AppError::internal_error)?;
                                cur.fetch_sub(1, Ordering::SeqCst);
                                Ok(())
                            }
                        },
                    )
                    .await;
                    if res.is_ok() {
                        guard.disarm();
                    }
                    res
                })
            };

        let open_a_task = spawn_concurrent_open(
            state.clone(),
            repo_a_dir.clone(),
            "win-11i-a",
            "clone-open-a",
            Arc::clone(&open_barrier),
            Arc::clone(&in_flight_opens),
            Arc::clone(&max_concurrent_opens),
        );
        let open_b_task = spawn_concurrent_open(
            state.clone(),
            repo_b_dir.clone(),
            "win-11i-b",
            "clone-open-b",
            Arc::clone(&open_barrier),
            Arc::clone(&in_flight_opens),
            Arc::clone(&max_concurrent_opens),
        );
        let (focus_a_res, focus_b_res) = join_pair_bounded(
            "concurrent-open-repo-a-and-b",
            Duration::from_secs(20),
            open_a_task,
            open_b_task,
        )
        .await;
        let focus_a = focus_a_res.expect("open window for repo A");
        let focus_b = focus_b_res.expect("open window for repo B");
        assert_eq!(
            max_concurrent_opens.load(Ordering::SeqCst),
            2,
            "two independent repo window opens must genuinely overlap concurrently"
        );
        assert_eq!(focus_a.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(focus_a.window_label, "win-11i-a");
        assert_eq!(focus_b.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(focus_b.window_label, "win-11i-b");

        // 核验同仓重开只聚焦原窗，绝不创建第二个窗口
        let refocus_a = focus_or_open_repo_in_state_with_window_creator(
            &state,
            WindowFocusRequest {
                path: repo_a_dir.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-11i-dup".to_string()),
                request_id: "refocus-a".to_string(),
            },
            |_, _| async { panic!("same repo must focus existing window without creating new") },
        )
        .await
        .expect("refocus existing repo A window");
        assert_eq!(refocus_a.outcome, WindowFocusOutcome::FocusedExisting);
        assert_eq!(refocus_a.window_label, "win-11i-a");

        // I-R2-P1-08 恢复断言：双仓并发开窗完成后显式登记书签、精确核对书签数与两仓 recent 具体路径及全新 AppState 持久化重载
        let bm_registered_a = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::AddBookmark {
                name: "Repo A".to_string(),
                worktree_path: repo_a_dir.to_string_lossy().into_owned(),
                folder_id: Some(folder_id.clone()),
            },
        )
        .await
        .expect("register repo A bookmark in Wave-11I folder");
        let bm_registered_dual = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::AddBookmark {
                name: "Repo B".to_string(),
                worktree_path: repo_b_dir.to_string_lossy().into_owned(),
                folder_id: Some(folder_id.clone()),
            },
        )
        .await
        .expect("register repo B bookmark in Wave-11I folder");
        assert_eq!(
            bm_registered_a.bookmarks.len(),
            2,
            "adding Repo A after slow_target must yield exactly 2 bookmarks"
        );
        assert_eq!(
            bm_registered_dual.bookmarks.len(),
            3,
            "dual-repo registration must yield exactly 3 bookmarks (slow_target + repo A + repo B)"
        );
        assert_eq!(
            bm_registered_dual.recents.len(),
            3,
            "recents must contain slow_target, repo A and repo B (exact count = 3)"
        );
        let canon_slow = fs::canonicalize(&slow_target).expect("canon slow_target");
        let canon_a = fs::canonicalize(&repo_a_dir).expect("canon repo_a_dir");
        let canon_b = fs::canonicalize(&repo_b_dir).expect("canon repo_b_dir");
        let recent_paths_canon: BTreeSet<PathBuf> = bm_registered_dual
            .recents
            .iter()
            .map(|r| fs::canonicalize(&r.worktree_path).expect("canon recent worktree"))
            .collect();
        assert_eq!(
            recent_paths_canon,
            [canon_slow.clone(), canon_a.clone(), canon_b.clone()]
                .into_iter()
                .collect::<BTreeSet<_>>(),
            "recents must contain exact canonical paths of slow_target, repo A, and repo B"
        );
        let restarted_dual = AppState::with_data_dir(&fixture.active_data_dir);
        restarted_dual.set_git_env_overrides(iso_envs.clone());
        let persisted_dual = commands::bookmarks_list_in_state(&restarted_dual)
            .await
            .expect("reload bookmarks after dual-repo open and registration");
        assert_eq!(persisted_dual.bookmarks.len(), 3);
        assert_eq!(persisted_dual.recents.len(), 3);
        let persisted_bm_paths: BTreeSet<PathBuf> = persisted_dual
            .bookmarks
            .iter()
            .map(|b| fs::canonicalize(&b.worktree_path).expect("canon persisted bookmark path"))
            .collect();
        assert_eq!(
            persisted_bm_paths,
            [canon_slow.clone(), canon_a.clone(), canon_b.clone()]
                .into_iter()
                .collect::<BTreeSet<_>>(),
            "reloaded bookmarks must persist slow_target, repo A, and repo B"
        );
        let persisted_recent_paths: BTreeSet<PathBuf> = persisted_dual
            .recents
            .iter()
            .map(|r| fs::canonicalize(&r.worktree_path).expect("canon persisted recent path"))
            .collect();
        assert_eq!(
            persisted_recent_paths,
            [canon_slow, canon_a, canon_b]
                .into_iter()
                .collect::<BTreeSet<_>>(),
            "reloaded recents must persist slow_target, repo A, and repo B"
        );

        // I-R2-P1-11 恢复断言：捕获整个身份阶段开始前的整段 Q11 六项基线，与下方逐次审计并存
        let wt_a_before_id = capture_dir_manifest(&repo_a_dir, true);
        let git_a_before_id = capture_dir_manifest(&repo_a_dir.join(".git"), false);
        let wt_b_before_id = capture_dir_manifest(&repo_b_dir, true);
        let git_b_before_id = capture_dir_manifest(&repo_b_dir.join(".git"), false);
        let app_data_before_id = capture_dir_manifest(&fixture.active_data_dir, false);

        // 逐次 Q11 审计：分别读取与设置 repo A / repo B 单仓身份，每次独立核验真实 argv、配置来源差集与另一独立仓 100% 零变动
        let id_a_init = q11_audited_get_identity(
            &fixture,
            &argv_spy,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityRequest {
                repo_id: repo_a_id.clone(),
            },
            "step2-get-repo-a",
        )
        .await
        .expect("read repo A initial identity");
        let id_b_init = q11_audited_get_identity(
            &fixture,
            &argv_spy,
            &state,
            &repo_b_dir,
            &repo_a_dir,
            RepoIdentityRequest {
                repo_id: repo_b_id.clone(),
            },
            "step2-get-repo-b",
        )
        .await
        .expect("read repo B initial identity");
        assert_eq!(id_a_init.user_name.origin, IdentityValueOrigin::Global);
        assert_eq!(id_b_init.user_name.origin, IdentityValueOrigin::Global);

        let set_a = q11_audited_set_identity(
            &fixture,
            &argv_spy,
            &state,
            &repo_a_dir,
            &repo_b_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_a_id.clone(),
                operation_id: "op-11i-id-a".to_string(),
                expected_config_version: id_a_init.config_version.clone(),
                expected_common_git_dir_path: id_a_init.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Hyacine RepoA".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "hyacine-a@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Enabled,
                },
            },
            "step2-set-repo-a",
        )
        .await
        .expect("set repo A local identity");
        assert!(set_a.all_succeeded);
        assert_eq!(set_a.snapshot.gpg_sign.effective_enabled, Some(true));

        let set_b = q11_audited_set_identity(
            &fixture,
            &argv_spy,
            &state,
            &repo_b_dir,
            &repo_a_dir,
            RepoIdentityUpdateRequest {
                repo_id: repo_b_id.clone(),
                operation_id: "op-11i-id-b".to_string(),
                expected_config_version: id_b_init.config_version.clone(),
                expected_common_git_dir_path: id_b_init.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Aglaea RepoB".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "aglaea-b@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Disabled,
                },
            },
            "step2-set-repo-b",
        )
        .await
        .expect("set repo B local identity");
        assert!(set_b.all_succeeded);
        assert_eq!(set_b.snapshot.gpg_sign.effective_enabled, Some(false));

        // I-R2-P1-11 恢复整段 Q11 差集断言：身份阶段起止跨两仓工作区、两个 .git、应用数据目录、全局与系统配置全部零附带变动
        let expected_only_config: BTreeSet<String> = ["config".to_string()].into_iter().collect();
        assert!(
            diff_manifests(&wt_a_before_id, &capture_dir_manifest(&repo_a_dir, true)).is_empty(),
            "whole-phase Q11: repo A worktree must remain 100% untouched"
        );
        assert!(
            diff_manifests(&wt_b_before_id, &capture_dir_manifest(&repo_b_dir, true)).is_empty(),
            "whole-phase Q11: repo B worktree must remain 100% untouched"
        );
        assert_eq!(
            diff_manifests(
                &git_a_before_id,
                &capture_dir_manifest(&repo_a_dir.join(".git"), false)
            ),
            expected_only_config,
            "whole-phase Q11: repo A .git diff must contain strictly 'config'"
        );
        assert_eq!(
            diff_manifests(
                &git_b_before_id,
                &capture_dir_manifest(&repo_b_dir.join(".git"), false)
            ),
            expected_only_config,
            "whole-phase Q11: repo B .git diff must contain strictly 'config'"
        );
        assert!(
            diff_manifests(
                &app_data_before_id,
                &capture_dir_manifest(&fixture.active_data_dir, false)
            )
            .is_empty(),
            "whole-phase Q11: active_data_dir must remain 100% untouched across identity phase"
        );
        assert_eq!(
            fs::read(&fixture.global_cfg_path).expect("global cfg"),
            global_bytes_initial
        );
        assert_eq!(
            fs::read(&fixture.system_cfg_path).expect("system cfg"),
            system_bytes_initial
        );

        // 两独立仓使用 BoundedPairBarrier 真正并发暂存与提交，核对作者与签名互不串扰（I-R2-P2-02）
        fs::write(repo_a_dir.join("repo_a_signed.txt"), b"signed by Hyacine\n")
            .expect("write repo_a_signed.txt");
        fs::write(
            repo_b_dir.join("repo_b_unsigned.txt"),
            b"unsigned by Aglaea\n",
        )
        .expect("write repo_b_unsigned.txt");

        let commit_barrier = BoundedPairBarrier::new("stage2-dual-commit", Duration::from_secs(15));
        let st_ca = state.clone();
        let st_cb = state.clone();
        let rid_a = repo_a_id.clone();
        let rid_b = repo_b_id.clone();
        let cb_a = Arc::clone(&commit_barrier);
        let cb_b = Arc::clone(&commit_barrier);

        let commit_a_task = tokio::spawn(async move {
            let mut guard = BarrierAbortGuard::new(Arc::clone(&cb_a));
            let snap_a1 = commands::repo_get_snapshot_in_state(&st_ca, rid_a.clone())
                .await
                .expect("refresh repo A");
            cb_a.wait().await.expect("stage2 commit barrier A");
            let staged_a = commands::repo_stage_paths_in_state(
                &st_ca,
                StagePathsRequest {
                    repo_id: rid_a.clone(),
                    paths: vec!["repo_a_signed.txt".to_string()],
                    operation_id: "op-11i-stage-a".to_string(),
                    expected_state_version: snap_a1.state_version,
                    expected_index_version: snap_a1.index_version,
                },
            )
            .await
            .expect("stage in repo A");
            let out = commands::repo_commit_in_state(
                &st_ca,
                CommitRequest {
                    repo_id: rid_a,
                    subject: "feat(a): signed commit with local identity".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-11i-commit-a".to_string(),
                    expected_state_version: staged_a.state_version,
                    expected_index_version: staged_a.index_version,
                },
            )
            .await
            .expect("commit signed in repo A");
            guard.disarm();
            out
        });

        let commit_b_task = tokio::spawn(async move {
            let mut guard = BarrierAbortGuard::new(Arc::clone(&cb_b));
            let snap_b1 = commands::repo_get_snapshot_in_state(&st_cb, rid_b.clone())
                .await
                .expect("refresh repo B");
            cb_b.wait().await.expect("stage2 commit barrier B");
            let staged_b = commands::repo_stage_paths_in_state(
                &st_cb,
                StagePathsRequest {
                    repo_id: rid_b.clone(),
                    paths: vec!["repo_b_unsigned.txt".to_string()],
                    operation_id: "op-11i-stage-b".to_string(),
                    expected_state_version: snap_b1.state_version,
                    expected_index_version: snap_b1.index_version,
                },
            )
            .await
            .expect("stage in repo B");
            let out = commands::repo_commit_in_state(
                &st_cb,
                CommitRequest {
                    repo_id: rid_b,
                    subject: "feat(b): unsigned commit with local identity".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-11i-commit-b".to_string(),
                    expected_state_version: staged_b.state_version,
                    expected_index_version: staged_b.index_version,
                },
            )
            .await
            .expect("commit unsigned in repo B");
            guard.disarm();
            out
        });

        let (committed_a, _committed_b) = join_pair_bounded(
            "concurrent-commit-repo-a-and-b",
            Duration::from_secs(20),
            commit_a_task,
            commit_b_task,
        )
        .await;

        assert_eq!(
            fixture.run_git_ok(&repo_a_dir, &["log", "-1", "--format=%an|%ae"], true),
            "Hyacine RepoA|hyacine-a@turret.local"
        );
        assert_eq!(
            fixture.run_git_ok(&repo_b_dir, &["log", "-1", "--format=%an|%ae"], true),
            "Aglaea RepoB|aglaea-b@turret.local"
        );
        let raw_commit_a = fixture.run_git_ok(&repo_a_dir, &["cat-file", "-p", "HEAD"], true);
        assert!(
            raw_commit_a.contains("gpgsig -----BEGIN PGP SIGNATURE-----")
                && raw_commit_a.contains("KEY=TURRET11IGPGKEY"),
            "repo A signed commit must contain isolated gpgsig header"
        );
        let _ = fixture.run_git_ok(&repo_a_dir, &["verify-commit", "HEAD"], true);
        assert!(gpg_double.read_calls_log().contains("--verify"));

        let raw_commit_b = fixture.run_git_ok(&repo_b_dir, &["cat-file", "-p", "HEAD"], true);
        assert!(
            !raw_commit_b.contains("gpgsig "),
            "repo B disabled-signing commit must not contain gpgsig"
        );

        // 先将 repo A main 提交推送至 origin，以便后续验证已推送 Amend 提示与远端同步
        record_op("op-11i-push-a-main");
        let push_a_main = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-push-a-main".to_string(),
                expected_state_version: committed_a.state_version,
            },
            |_| {},
        )
        .await
        .expect("push repo A main to origin");
        assert!(!push_a_main.rejected_non_fast_forward);

        // ------------------------------------------------------------------
        // 阶段 3：浏览非当前分支不改 HEAD -> Checkout -> Amend（仅改说明保持树+原生回读标题正文 & 已推送提示）-> 无上游验证后 Publish
        // ------------------------------------------------------------------
        let head_before_browse = fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD"], true);
        let refs_a = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_a_id.clone(),
            },
        )
        .await
        .expect("list refs on repo A");
        assert!(refs_a
            .remote_branches
            .iter()
            .any(|r| r.full_name == "refs/remotes/origin/feat/browse-only"));

        let browse_page = commands::repo_list_history_in_state(
            &state,
            CommitHistoryRequest {
                repo_id: repo_a_id.clone(),
                ref_name: Some("refs/remotes/origin/feat/browse-only".to_string()),
                limit: 20,
                cursor: None,
                request_id: "req-11i-browse-history".to_string(),
            },
        )
        .await
        .expect("browse history of non-HEAD branch");
        assert!(browse_page
            .entries
            .iter()
            .any(|e| e.subject == "feat(browse): non-HEAD branch commit"));
        let browse_detail = commands::repo_get_commit_detail_in_state(
            &state,
            CommitDetailRequest {
                repo_id: repo_a_id.clone(),
                commit_oid: browse_page.entries[0].oid.clone(),
                parent_oid: None,
                request_id: "req-11i-browse-detail".to_string(),
            },
        )
        .await
        .expect("read commit detail on non-HEAD branch");
        assert!(browse_detail
            .files
            .iter()
            .any(|f| f.repo_path == "browse_only.txt"));

        assert_eq!(
            fixture.run_git_ok(&repo_a_dir, &["symbolic-ref", "HEAD"], true),
            "refs/heads/main"
        );
        assert_eq!(
            fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD"], true),
            head_before_browse
        );

        let pushed_amend_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: repo_a_id.clone(),
            },
        )
        .await
        .expect("read pushed amend baseline on main");
        assert!(pushed_amend_base.is_pushed_to_upstream);
        assert_eq!(
            pushed_amend_base.upstream_ref.as_deref(),
            Some("refs/remotes/origin/main")
        );

        let co_browse = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_a_id.clone(),
                target_ref: "refs/remotes/origin/feat/browse-only".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11i-co-browse".to_string(),
                expected_state_version: push_a_main.snapshot.state_version,
                expected_target_oid: None,
            },
        )
        .await
        .expect("checkout non-HEAD ref");
        assert_eq!(co_browse.snapshot.head_kind, HeadKind::Detached);
        assert!(repo_a_dir.join("browse_only.txt").is_file());

        let co_main = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_a_id.clone(),
                target_ref: "main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11i-co-main".to_string(),
                expected_state_version: co_browse.snapshot.state_version,
                expected_target_oid: None,
            },
        )
        .await
        .expect("checkout back to main");
        assert_eq!(co_main.snapshot.head_branch.as_deref(), Some("main"));

        let br_pub = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: repo_a_id.clone(),
                name: "feat/11i-publish".to_string(),
                start_point: None,
                checkout_after_create: true,
                track_upstream: false,
                operation_id: "op-11i-create-pub-br".to_string(),
                expected_state_version: co_main.snapshot.state_version,
            },
        )
        .await
        .expect("create and checkout feat/11i-publish");
        assert_eq!(
            br_pub.snapshot.head_branch.as_deref(),
            Some("feat/11i-publish")
        );

        fs::write(repo_a_dir.join("publish_feature.txt"), b"feature payload\n")
            .expect("write publish_feature.txt");
        let snap_pub0 = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("refresh on publish branch");
        let staged_pub = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: repo_a_id.clone(),
                paths: vec!["publish_feature.txt".to_string()],
                operation_id: "op-11i-stage-pub".to_string(),
                expected_state_version: snap_pub0.state_version,
                expected_index_version: snap_pub0.index_version,
            },
        )
        .await
        .expect("stage publish_feature.txt");
        let committed_pub = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: repo_a_id.clone(),
                subject: "feat(pub): initial unpushed commit".to_string(),
                body: "original body".to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-11i-commit-pub".to_string(),
                expected_state_version: staged_pub.state_version,
                expected_index_version: staged_pub.index_version,
            },
        )
        .await
        .expect("commit on feat/11i-publish");

        let tree_before_amend =
            fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD^{tree}"], true);
        let parent_before_amend = fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD^"], true);
        let unpushed_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: repo_a_id.clone(),
            },
        )
        .await
        .expect("get unpushed amend baseline");
        assert!(!unpushed_base.is_pushed_to_upstream);
        assert!(unpushed_base.upstream_ref.is_none());
        assert_eq!(unpushed_base.subject, "feat(pub): initial unpushed commit");
        assert_eq!(unpushed_base.body, "original body");

        let amended_pub = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: repo_a_id.clone(),
                subject: "feat(pub): reworded message-only amend".to_string(),
                body: "updated body kept tree intact".to_string(),
                amend: true,
                no_verify: false,
                operation_id: "op-11i-amend-pub".to_string(),
                expected_state_version: committed_pub.state_version,
                expected_index_version: committed_pub.index_version,
            },
        )
        .await
        .expect("message-only amend must succeed");
        assert_ne!(amended_pub.head_oid, committed_pub.head_oid);
        assert_eq!(
            fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD^{tree}"], true),
            tree_before_amend
        );
        assert_eq!(
            fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD^"], true),
            parent_before_amend
        );
        // 原生只读回读核对 Amend 后的最终提交标题与正文（I-R1-P1-11）
        assert_eq!(
            fixture.run_git_ok(
                &repo_a_dir,
                &["log", "-1", "--format=%s%n---%n%b", "HEAD"],
                true
            ),
            "feat(pub): reworded message-only amend\n---\nupdated body kept tree intact"
        );
        let amended_oid = amended_pub.head_oid.clone().expect("amended oid");

        // Publish 前显式核验当前分支无上游（refs 与原生 local git config 双向确认）
        let refs_before_pub = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_a_id.clone(),
            },
        )
        .await
        .expect("list refs before publish");
        let pub_branch_before = refs_before_pub
            .local_branches
            .iter()
            .find(|b| b.short_name == "feat/11i-publish")
            .expect("feat/11i-publish exists before publish");
        assert!(
            pub_branch_before.upstream_full_name.is_none(),
            "feat/11i-publish must have no upstream before Publish"
        );
        let pre_pub_remote_probe = fixture
            .build_git_cmd(
                &repo_a_dir,
                &[
                    "config",
                    "--local",
                    "--get",
                    "branch.feat/11i-publish.remote",
                ],
                true,
            )
            .output()
            .expect("probe branch.feat/11i-publish.remote before publish");
        assert_eq!(
            pre_pub_remote_probe.status.code(),
            Some(1),
            "branch.feat/11i-publish.remote must be unset before Publish"
        );

        record_op("op-11i-publish");
        let published = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("feat/11i-publish".to_string()),
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-publish".to_string(),
                expected_state_version: amended_pub.state_version,
            },
            |_| {},
        )
        .await
        .expect("publish unpushed branch to origin");
        assert!(!published.rejected_non_fast_forward);
        assert_eq!(
            fixture.run_git_ok(&bare_a, &["rev-parse", "refs/heads/feat/11i-publish"], true),
            amended_oid
        );
        let pub_branch_ref = published
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "feat/11i-publish")
            .expect("published branch in refs");
        assert_eq!(
            pub_branch_ref.upstream_full_name.as_deref(),
            Some("refs/remotes/origin/feat/11i-publish")
        );
        assert_eq!(
            fixture.run_git_ok(
                &repo_a_dir,
                &[
                    "config",
                    "--local",
                    "--get",
                    "branch.feat/11i-publish.remote"
                ],
                true
            ),
            "origin"
        );

        let back_main = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_a_id.clone(),
                target_ref: "main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11i-back-main".to_string(),
                expected_state_version: published.snapshot.state_version,
                expected_target_oid: None,
            },
        )
        .await
        .expect("checkout back to main before pull tests");

        // ------------------------------------------------------------------
        // 阶段 4：另一克隆推进远端 -> Pull Merge & Pull --rebase（全部冲突退出走正式 action_dispatch_in_state）
        // ------------------------------------------------------------------
        let peer_dir = fixture.root.join("peer-clone");
        fixture.run_git_ok(
            &fixture.root,
            &[
                "clone",
                &bare_a_url,
                &strip_windows_verbatim_prefix(&peer_dir).to_string_lossy(),
            ],
            false,
        );
        fixture.run_git_ok(
            &peer_dir,
            &["config", "--local", "user.name", "Peer Dev"],
            false,
        );
        fixture.run_git_ok(
            &peer_dir,
            &["config", "--local", "user.email", "peer@turret.local"],
            false,
        );
        fixture.run_git_ok(
            &peer_dir,
            &["config", "--local", "commit.gpgsign", "false"],
            false,
        );

        // 4a. 无冲突 Pull Merge
        fs::write(peer_dir.join("peer_step1.txt"), b"peer step 1\n").expect("write peer_step1");
        fixture.run_git_ok(&peer_dir, &["add", "peer_step1.txt"], false);
        fixture.run_git_ok(&peer_dir, &["commit", "-m", "feat(peer): step 1"], false);
        fixture.run_git_ok(&peer_dir, &["push", "origin", "main"], false);
        let peer_step1_oid = fixture.run_git_ok(&bare_a, &["rev-parse", "refs/heads/main"], true);

        record_op("op-11i-pull-merge-clean");
        let pull_merge_ok = commands::repo_pull_with_sink_in_state(
            &state,
            PullRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-pull-merge-clean".to_string(),
                expected_state_version: back_main.snapshot.state_version,
            },
            |_| {},
        )
        .await
        .expect("clean pull merge must succeed");
        assert!(!pull_merge_ok.has_conflicts);
        assert_eq!(
            pull_merge_ok.snapshot.head_oid.as_deref(),
            Some(peer_step1_oid.as_str())
        );

        // 4b. 无冲突 Pull --rebase
        fs::write(peer_dir.join("peer_step2.txt"), b"peer step 2\n").expect("write peer_step2");
        fixture.run_git_ok(&peer_dir, &["add", "peer_step2.txt"], false);
        fixture.run_git_ok(&peer_dir, &["commit", "-m", "feat(peer): step 2"], false);
        fixture.run_git_ok(&peer_dir, &["push", "origin", "main"], false);
        let peer_step2_oid = fixture.run_git_ok(&bare_a, &["rev-parse", "refs/heads/main"], true);

        fs::write(repo_a_dir.join("local_rebase_clean.txt"), b"local clean\n")
            .expect("write local_rebase_clean");
        let snap_rb_pre = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("refresh before local commit");
        let staged_rb_pre = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: repo_a_id.clone(),
                paths: vec!["local_rebase_clean.txt".to_string()],
                operation_id: "op-11i-stage-rb-clean".to_string(),
                expected_state_version: snap_rb_pre.state_version,
                expected_index_version: snap_rb_pre.index_version,
            },
        )
        .await
        .expect("stage local_rebase_clean");
        let committed_rb_local = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: repo_a_id.clone(),
                subject: "feat(a): local commit before pull rebase".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-11i-commit-rb-local".to_string(),
                expected_state_version: staged_rb_pre.state_version,
                expected_index_version: staged_rb_pre.index_version,
            },
        )
        .await
        .expect("commit local before pull rebase");

        record_op("op-11i-pull-rebase-clean");
        let pull_rebase_ok = commands::repo_pull_with_sink_in_state(
            &state,
            PullRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Rebase,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-pull-rebase-clean".to_string(),
                expected_state_version: committed_rb_local.state_version,
            },
            |_| {},
        )
        .await
        .expect("clean pull rebase must succeed");
        assert!(!pull_rebase_ok.has_conflicts);
        assert_eq!(
            pull_rebase_ok.snapshot.operation_kind,
            RepoOperationKind::None
        );
        assert_eq!(
            fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD^"], true),
            peer_step2_oid
        );

        record_op("op-11i-push-sync-before-conflict");
        let _synced_main = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-push-sync-before-conflict".to_string(),
                expected_state_version: pull_rebase_ok.snapshot.state_version,
            },
            |_| {},
        )
        .await
        .expect("push synced main before conflict tests");
        fixture.run_git_ok(&peer_dir, &["pull", "--ff-only", "origin", "main"], false);

        // 4c. 制造双侧同文件分叉冲突（shared.txt）
        fs::write(
            peer_dir.join("shared.txt"),
            b"line-1\npeer-conflict-side\nline-3\n",
        )
        .expect("write peer conflict");
        fixture.run_git_ok(&peer_dir, &["add", "shared.txt"], false);
        fixture.run_git_ok(
            &peer_dir,
            &["commit", "-m", "feat(peer): diverge shared"],
            false,
        );
        fixture.run_git_ok(&peer_dir, &["push", "origin", "main"], false);
        let remote_conflict_oid =
            fixture.run_git_ok(&bare_a, &["rev-parse", "refs/heads/main"], true);

        let local_conflict_content = b"line-1\nlocal-conflict-side\nline-3\n";
        fs::write(repo_a_dir.join("shared.txt"), local_conflict_content)
            .expect("write local conflict");
        let snap_conf_pre = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("refresh before local conflict commit");
        let staged_conf = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: repo_a_id.clone(),
                paths: vec!["shared.txt".to_string()],
                operation_id: "op-11i-stage-conf".to_string(),
                expected_state_version: snap_conf_pre.state_version,
                expected_index_version: snap_conf_pre.index_version,
            },
        )
        .await
        .expect("stage local conflict commit");
        let local_conf_committed = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: repo_a_id.clone(),
                subject: "feat(a): diverge shared locally".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-11i-commit-conf".to_string(),
                expected_state_version: staged_conf.state_version,
                expected_index_version: staged_conf.index_version,
            },
        )
        .await
        .expect("commit local conflict divergence");
        let local_conflict_oid = local_conf_committed
            .head_oid
            .clone()
            .expect("local conflict oid");

        // (i) Pull Merge 冲突 -> 过期版本 StaleState 负例 -> 正式 action_dispatch Abort 完整恢复
        record_op("op-11i-pull-merge-conflict");
        let merge_conf = commands::repo_pull_with_sink_in_state(
            &state,
            PullRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-pull-merge-conflict".to_string(),
                expected_state_version: local_conf_committed.state_version,
            },
            |_| {},
        )
        .await
        .expect("pull merge conflict returns structured has_conflicts");
        assert!(merge_conf.has_conflicts);
        assert_eq!(
            merge_conf.snapshot.operation_kind,
            RepoOperationKind::Merging
        );
        assert_eq!(merge_conf.snapshot.conflict_count, 1);
        assert!(fixture
            .run_git_ok(&repo_a_dir, &["ls-files", "-u"], true)
            .contains("shared.txt"));

        // 过期版本必须被正式 action_dispatch 门禁拒绝且冲突现场完好
        let stale_exit_err = commands::action_dispatch_in_state(
            &state,
            format!(
                "operation.exit:abort:op-11i-merge-abort-stale:{}:{}",
                merge_conf.snapshot.state_version.saturating_sub(1),
                merge_conf.snapshot.index_version
            ),
            Some(repo_a_id.clone()),
            Some("win-11i-a"),
            None,
        )
        .await
        .expect_err(
            "stale expectedStateVersion must be rejected by action_dispatch operation.exit",
        );
        assert_eq!(stale_exit_err.code, AppErrorCode::StaleState);
        assert!(fixture
            .run_git_ok(&repo_a_dir, &["ls-files", "-u"], true)
            .contains("shared.txt"));

        commands::action_dispatch_in_state(
            &state,
            format!(
                "operation.exit:abort:op-11i-merge-abort:{}:{}",
                merge_conf.snapshot.state_version, merge_conf.snapshot.index_version
            ),
            Some(repo_a_id.clone()),
            Some("win-11i-a"),
            None,
        )
        .await
        .expect("dispatch formal operation.exit:abort for pull merge conflict");
        let merge_aborted = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("snapshot after merge abort");
        let refs_after_merge_abort = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_a_id.clone(),
            },
        )
        .await
        .expect("refs after merge abort");
        assert_eq!(merge_aborted.operation_kind, RepoOperationKind::None);
        assert_eq!(merge_aborted.conflict_count, 0);
        assert_eq!(
            merge_aborted.head_oid.as_deref(),
            Some(local_conflict_oid.as_str())
        );
        assert_eq!(
            refs_after_merge_abort.head_oid.as_deref(),
            Some(local_conflict_oid.as_str())
        );
        assert!(fixture
            .run_git_ok(&repo_a_dir, &["ls-files", "-u"], true)
            .is_empty());
        assert_eq!(
            fs::read(repo_a_dir.join("shared.txt")).expect("read shared.txt after merge abort"),
            local_conflict_content
        );

        // (ii) Pull --rebase 冲突 -> 正式 action_dispatch Abort -> 再次冲突解决暂存后正式 action_dispatch Continue
        record_op("op-11i-pull-rebase-conflict-1");
        let rebase_conf_1 = commands::repo_pull_with_sink_in_state(
            &state,
            PullRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Rebase,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-pull-rebase-conflict-1".to_string(),
                expected_state_version: merge_aborted.state_version,
            },
            |_| {},
        )
        .await
        .expect("pull rebase conflict 1");
        assert!(rebase_conf_1.has_conflicts);
        assert_eq!(
            rebase_conf_1.snapshot.operation_kind,
            RepoOperationKind::Rebasing
        );
        assert_eq!(rebase_conf_1.snapshot.conflict_count, 1);

        commands::action_dispatch_in_state(
            &state,
            format!(
                "operation.exit:abort:op-11i-rebase-abort:{}:{}",
                rebase_conf_1.snapshot.state_version, rebase_conf_1.snapshot.index_version
            ),
            Some(repo_a_id.clone()),
            Some("win-11i-a"),
            None,
        )
        .await
        .expect("dispatch formal operation.exit:abort for pull rebase conflict");
        let rebase_aborted = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("snapshot after rebase abort");
        assert_eq!(rebase_aborted.operation_kind, RepoOperationKind::None);
        assert_eq!(
            rebase_aborted.head_oid.as_deref(),
            Some(local_conflict_oid.as_str())
        );
        assert!(fixture
            .run_git_ok(&repo_a_dir, &["ls-files", "-u"], true)
            .is_empty());
        assert_eq!(
            fs::read(repo_a_dir.join("shared.txt")).expect("read shared.txt after rebase abort"),
            local_conflict_content
        );

        record_op("op-11i-pull-rebase-conflict-2");
        let rebase_conf_2 = commands::repo_pull_with_sink_in_state(
            &state,
            PullRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Rebase,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-pull-rebase-conflict-2".to_string(),
                expected_state_version: rebase_aborted.state_version,
            },
            |_| {},
        )
        .await
        .expect("pull rebase conflict 2");
        assert!(rebase_conf_2.has_conflicts);
        let resolved_rebase_content = b"line-1\nresolved-rebase-11i\nline-3\n";
        fs::write(repo_a_dir.join("shared.txt"), resolved_rebase_content)
            .expect("resolve rebase conflict");
        let staged_res = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: repo_a_id.clone(),
                paths: vec!["shared.txt".to_string()],
                operation_id: "op-11i-stage-rebase-resolved".to_string(),
                expected_state_version: rebase_conf_2.snapshot.state_version,
                expected_index_version: rebase_conf_2.snapshot.index_version,
            },
        )
        .await
        .expect("stage resolved rebase conflict");
        commands::action_dispatch_in_state(
            &state,
            format!(
                "operation.exit:continue:op-11i-rebase-continue:{}:{}",
                staged_res.state_version, staged_res.index_version
            ),
            Some(repo_a_id.clone()),
            Some("win-11i-a"),
            None,
        )
        .await
        .expect("dispatch formal operation.exit:continue for pull rebase conflict");
        let rebase_continued = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("snapshot after rebase continue");
        let refs_after_rb = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_a_id.clone(),
            },
        )
        .await
        .expect("refs after rebase continue");
        let rb_head_oid = fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD"], true);
        assert_eq!(rebase_continued.operation_kind, RepoOperationKind::None);
        assert_eq!(rebase_continued.conflict_count, 0);
        assert_eq!(
            rebase_continued.head_oid.as_deref(),
            Some(rb_head_oid.as_str())
        );
        assert_eq!(
            refs_after_rb.head_oid.as_deref(),
            Some(rb_head_oid.as_str())
        );
        assert_eq!(
            fixture.run_git_ok(&repo_a_dir, &["rev-parse", "HEAD^"], true),
            remote_conflict_oid
        );
        assert_eq!(
            fs::read(repo_a_dir.join("shared.txt")).expect("read shared.txt after rebase continue"),
            resolved_rebase_content
        );

        // (iii) Pull Merge 冲突 -> 解决暂存 -> 正式 action_dispatch Continue -> 核对精确双父 OID、文件内容与 refs 一致性
        record_op("op-11i-push-after-rb-cont");
        let _ = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-push-after-rb-cont".to_string(),
                expected_state_version: rebase_continued.state_version,
            },
            |_| {},
        )
        .await
        .expect("push after rebase continue");
        fixture.run_git_ok(&peer_dir, &["pull", "--ff-only", "origin", "main"], false);
        fs::write(
            peer_dir.join("shared.txt"),
            b"line-1\npeer-merge-cont\nline-3\n",
        )
        .expect("write peer merge cont");
        fixture.run_git_ok(&peer_dir, &["add", "shared.txt"], false);
        fixture.run_git_ok(
            &peer_dir,
            &["commit", "-m", "feat(peer): merge cont side"],
            false,
        );
        fixture.run_git_ok(&peer_dir, &["push", "origin", "main"], false);
        let peer_merge_cont_oid =
            fixture.run_git_ok(&bare_a, &["rev-parse", "refs/heads/main"], true);

        fs::write(
            repo_a_dir.join("shared.txt"),
            b"line-1\nlocal-merge-cont\nline-3\n",
        )
        .expect("write local merge cont");
        let snap_mc = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("refresh before merge cont");
        let staged_mc = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: repo_a_id.clone(),
                paths: vec!["shared.txt".to_string()],
                operation_id: "op-11i-stage-mc".to_string(),
                expected_state_version: snap_mc.state_version,
                expected_index_version: snap_mc.index_version,
            },
        )
        .await
        .expect("stage mc");
        let local_mc = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: repo_a_id.clone(),
                subject: "feat(a): local merge cont side".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-11i-commit-mc".to_string(),
                expected_state_version: staged_mc.state_version,
                expected_index_version: staged_mc.index_version,
            },
        )
        .await
        .expect("commit local mc");
        let local_mc_oid = local_mc.head_oid.clone().expect("local_mc_oid");

        record_op("op-11i-pull-merge-cont-trigger");
        let merge_conf_2 = commands::repo_pull_with_sink_in_state(
            &state,
            PullRequest {
                repo_id: repo_a_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-pull-merge-cont-trigger".to_string(),
                expected_state_version: local_mc.state_version,
            },
            |_| {},
        )
        .await
        .expect("trigger merge conflict for continue");
        assert!(merge_conf_2.has_conflicts);
        let resolved_merge_content = b"line-1\nresolved-merge-11i\nline-3\n";
        fs::write(repo_a_dir.join("shared.txt"), resolved_merge_content)
            .expect("resolve merge conflict");
        let staged_mc_res = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: repo_a_id.clone(),
                paths: vec!["shared.txt".to_string()],
                operation_id: "op-11i-stage-mc-res".to_string(),
                expected_state_version: merge_conf_2.snapshot.state_version,
                expected_index_version: merge_conf_2.snapshot.index_version,
            },
        )
        .await
        .expect("stage resolved merge");

        commands::action_dispatch_in_state(
            &state,
            format!(
                "operation.exit:continue:op-11i-merge-continue:{}:{}",
                staged_mc_res.state_version, staged_mc_res.index_version
            ),
            Some(repo_a_id.clone()),
            Some("win-11i-a"),
            None,
        )
        .await
        .expect("dispatch formal operation.exit:continue for pull merge conflict");
        let merge_continued = commands::repo_get_snapshot_in_state(&state, repo_a_id.clone())
            .await
            .expect("snapshot after merge continue");
        let refs_after_mc = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_a_id.clone(),
            },
        )
        .await
        .expect("refs after merge continue");
        assert_eq!(merge_continued.operation_kind, RepoOperationKind::None);
        assert_eq!(merge_continued.conflict_count, 0);
        assert!(fixture
            .run_git_ok(&repo_a_dir, &["ls-files", "-u"], true)
            .is_empty());

        let parents_line = fixture.run_git_ok(
            &repo_a_dir,
            &["rev-list", "--parents", "-n", "1", "HEAD"],
            true,
        );
        let parent_tokens: Vec<&str> = parents_line.split_whitespace().collect();
        assert_eq!(
            parent_tokens.len(),
            3,
            "Merge Continue must produce a 2-parent merge commit: {parents_line}"
        );
        let merge_head_oid = parent_tokens[0];
        assert_eq!(
            parent_tokens[1], local_mc_oid,
            "Merge Continue first parent must equal local pre-merge commit OID"
        );
        assert_eq!(
            parent_tokens[2], peer_merge_cont_oid,
            "Merge Continue second parent must equal remote peer commit OID"
        );
        assert_eq!(
            fs::read(repo_a_dir.join("shared.txt")).expect("read resolved merge shared.txt"),
            resolved_merge_content
        );
        assert_eq!(merge_continued.head_oid.as_deref(), Some(merge_head_oid));
        assert_eq!(refs_after_mc.head_oid.as_deref(), Some(merge_head_oid));
        let main_ref_after_mc = refs_after_mc
            .local_branches
            .iter()
            .find(|b| b.short_name == "main")
            .expect("main local branch ref");
        assert_eq!(main_ref_after_mc.target_oid, merge_head_oid);

        let _ = commands::repo_close_in_state(&state, repo_a_id).await;
        let _ = commands::repo_close_in_state(&state, repo_b_id).await;
    });

    // I-R1-P2-02：按本例仓库与操作 ID 精准核查零活跃同步残留，避免并行测试互相误报
    for repo_id in tracked_repo_ids
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
    {
        assert_eq!(
            active_sync_operation_count_for_repo(repo_id),
            0,
            "sync operations must be zero for repo '{repo_id}'"
        );
    }
    for op_id in tracked_op_ids
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
    {
        assert!(
            !is_sync_operation_active(op_id),
            "sync operation '{op_id}' must not remain active"
        );
    }
    fixture.assert_isolated_unchanged();
}

// ============================================================================
// 11I 多仓并发焦点不串流 + 受控前台认证（HTTP Askpass & 跨平台 Python SSH）+ 同路径交付漂移拦截
// ============================================================================

#[test]
fn wave_11i_multi_window_focus_stream_isolation_foreground_auth_and_11d_r2_guards() {
    let fixture = Isolated11IFixture::new(
        "focus-auth-r2",
        "[user]\n\tname = Global Auth 11I\n\temail = auth-11i@turret.example\n[commit]\n\tgpgsign = false\n",
    );
    let iso_envs = fixture.git_env_overrides();
    let tracked_repo_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let tracked_op_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let record_op = |op_id: &str| {
        tracked_op_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(op_id.to_string());
    };

    let rt = build_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&fixture.active_data_dir);
        state.set_git_env_overrides(iso_envs.clone());

        // ------------------------------------------------------------------
        // 1. 真正并发开双窗 + 双仓分别推进远端后并发 Fetch（非空/连续 seq/唯一终态/不串流）
        // ------------------------------------------------------------------
        let (bare1, seed1, url1) = create_seeded_bare_remote(&fixture, "multi-1", false);
        let (bare2, seed2, url2) = create_seeded_bare_remote(&fixture, "multi-2", false);
        let dir1 = fixture.root.join("clone-multi-1");
        let dir2 = fixture.root.join("clone-multi-2");

        let c1 = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: url1,
                target_path: dir1.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11i-m1-clone".to_string(),
            },
            |_| {},
        )
        .await
        .expect("clone multi 1");
        let c2 = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: url2,
                target_path: dir2.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11i-m2-clone".to_string(),
            },
            |_| {},
        )
        .await
        .expect("clone multi 2");
        let r1 = c1.repo_id.expect("r1 id");
        let r2 = c2.repo_id.expect("r2 id");
        tracked_repo_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend([r1.clone(), r2.clone()]);

        // 纯净 request_id + 有界跨任务屏障证明两个窗口真实并发打开（I-R2-P2-02）
        let open_barrier = BoundedPairBarrier::new("stage5-multi-window-open", Duration::from_secs(15));
        let active_opens = Arc::new(AtomicUsize::new(0));
        let max_opens = Arc::new(AtomicUsize::new(0));
        let st_o1 = state.clone();
        let st_o2 = state.clone();
        let d1_c = dir1.clone();
        let d2_c = dir2.clone();
        let b1 = Arc::clone(&open_barrier);
        let b2 = Arc::clone(&open_barrier);
        let a1 = Arc::clone(&active_opens);
        let a2 = Arc::clone(&active_opens);
        let m1 = Arc::clone(&max_opens);
        let m2 = Arc::clone(&max_opens);

        let o1 = tokio::spawn(async move {
            let mut guard = BarrierAbortGuard::new(Arc::clone(&b1));
            let res = focus_or_open_repo_in_state_with_window_creator(
                &st_o1,
                WindowFocusRequest {
                    path: d1_c.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-11i-focus-1".to_string()),
                    request_id: "clone-open-m1".to_string(),
                },
                move |_, _| {
                    let b = Arc::clone(&b1);
                    let a = Arc::clone(&a1);
                    let m = Arc::clone(&m1);
                    async move {
                        let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                        m.fetch_max(cur, Ordering::SeqCst);
                        b.wait().await.map_err(AppError::internal_error)?;
                        a.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    }
                },
            )
            .await;
            if res.is_ok() {
                guard.disarm();
            }
            res
        });
        let o2 = tokio::spawn(async move {
            let mut guard = BarrierAbortGuard::new(Arc::clone(&b2));
            let res = focus_or_open_repo_in_state_with_window_creator(
                &st_o2,
                WindowFocusRequest {
                    path: d2_c.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-11i-focus-2".to_string()),
                    request_id: "clone-open-m2".to_string(),
                },
                move |_, _| {
                    let b = Arc::clone(&b2);
                    let a = Arc::clone(&a2);
                    let m = Arc::clone(&m2);
                    async move {
                        let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                        m.fetch_max(cur, Ordering::SeqCst);
                        b.wait().await.map_err(AppError::internal_error)?;
                        a.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    }
                },
            )
            .await;
            if res.is_ok() {
                guard.disarm();
            }
            res
        });
        let (o1_res, o2_res) = join_pair_bounded(
            "concurrent-open-multi-win-1-and-2",
            Duration::from_secs(20),
            o1,
            o2,
        )
        .await;
        let _ = o1_res.expect("open win 1");
        let _ = o2_res.expect("open win 2");
        assert_eq!(
            max_opens.load(Ordering::SeqCst),
            2,
            "multi-window opens must overlap concurrently"
        );

        // 焦点动作路由仅命中当前聚焦窗，不误触发未聚焦窗口
        let targets = [
            ActionTargetWindow {
                label: "win-11i-focus-1".to_string(),
                focused: false,
            },
            ActionTargetWindow {
                label: "win-11i-focus-2".to_string(),
                focused: true,
            },
        ];
        let mut delivered_to = Vec::new();
        let delivery = dispatch_action_envelope_to_targets(
            "repo.fetch",
            Some(r2.clone()),
            &targets,
            |label, ev| {
                delivered_to.push((label.to_string(), ev.payload.action_id.clone()));
                Ok(())
            },
        )
        .expect("dispatch action to focused window");
        assert_eq!(
            delivery.target_window_label.as_deref(),
            Some("win-11i-focus-2")
        );
        assert_eq!(
            delivered_to,
            vec![("win-11i-focus-2".to_string(), "repo.fetch".to_string())]
        );

        // 先分别向 bare1 / bare2 推送不同新提交，再通过 Barrier(2) 并发 Fetch 并核验流不变量与各自原生远端 OID
        fs::write(seed1.join("remote_update_1.txt"), b"remote 1 payload\n")
            .expect("write seed1 update");
        fixture.run_git_ok(&seed1, &["add", "remote_update_1.txt"], false);
        fixture.run_git_ok(&seed1, &["commit", "-m", "feat(m1): advance remote 1"], false);
        fixture.run_git_ok(&seed1, &["push", "origin", "main"], false);
        let expected_m1_oid = fixture.run_git_ok(&bare1, &["rev-parse", "refs/heads/main"], true);

        fs::write(seed2.join("remote_update_2.txt"), b"remote 2 payload\n")
            .expect("write seed2 update");
        fixture.run_git_ok(&seed2, &["add", "remote_update_2.txt"], false);
        fixture.run_git_ok(&seed2, &["commit", "-m", "feat(m2): advance remote 2"], false);
        fixture.run_git_ok(&seed2, &["push", "origin", "main"], false);
        let expected_m2_oid = fixture.run_git_ok(&bare2, &["rev-parse", "refs/heads/main"], true);
        assert_ne!(expected_m1_oid, expected_m2_oid);

        let fetch_barrier = BoundedPairBarrier::new("stage5-concurrent-fetch", Duration::from_secs(15));
        let frames_1 = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let frames_2 = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let f1_cb = Arc::clone(&frames_1);
        let f2_cb = Arc::clone(&frames_2);
        let s1_ver = state
            .repo_manager
            .get_handle(&r1)
            .expect("h1")
            .latest_snapshot()
            .state_version;
        let s2_ver = state
            .repo_manager
            .get_handle(&r2)
            .expect("h2")
            .latest_snapshot()
            .state_version;

        record_op("op-11i-conc-fetch-1");
        record_op("op-11i-conc-fetch-2");
        let st_1 = state.clone();
        let st_2 = state.clone();
        let r1_c = r1.clone();
        let r2_c = r2.clone();
        let fb1 = Arc::clone(&fetch_barrier);
        let fb2 = Arc::clone(&fetch_barrier);
        let t1 = tokio::spawn(async move {
            let mut guard = BarrierAbortGuard::new(Arc::clone(&fb1));
            fb1.wait().await.map_err(AppError::internal_error)?;
            guard.disarm();
            commands::repo_fetch_with_sink_in_state(
                &st_1,
                FetchRequest {
                    repo_id: r1_c,
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11i-conc-fetch-1".to_string(),
                    expected_state_version: s1_ver,
                },
                move |f| f1_cb.lock().unwrap_or_else(|e| e.into_inner()).push(f),
            )
            .await
        });
        let t2 = tokio::spawn(async move {
            let mut guard = BarrierAbortGuard::new(Arc::clone(&fb2));
            fb2.wait().await.map_err(AppError::internal_error)?;
            guard.disarm();
            commands::repo_fetch_with_sink_in_state(
                &st_2,
                FetchRequest {
                    repo_id: r2_c,
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11i-conc-fetch-2".to_string(),
                    expected_state_version: s2_ver,
                },
                move |f| f2_cb.lock().unwrap_or_else(|e| e.into_inner()).push(f),
            )
            .await
        });
        let (resp_1_res, resp_2_res) = join_pair_bounded(
            "concurrent-fetch-multi-win-1-and-2",
            Duration::from_secs(25),
            t1,
            t2,
        )
        .await;
        let resp_1 = resp_1_res.expect("concurrent fetch 1 ok");
        let resp_2 = resp_2_res.expect("concurrent fetch 2 ok");

        let captured_f1 = frames_1.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let captured_f2 = frames_2.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_sync_stream_invariants(&captured_f1, "op-11i-conc-fetch-1", "completed");
        assert_sync_stream_invariants(&captured_f2, "op-11i-conc-fetch-2", "completed");

        assert_eq!(
            fixture.run_git_ok(&dir1, &["rev-parse", "refs/remotes/origin/main"], true),
            expected_m1_oid
        );
        assert_eq!(
            fixture.run_git_ok(&dir2, &["rev-parse", "refs/remotes/origin/main"], true),
            expected_m2_oid
        );
        assert_eq!(
            resp_1
                .refs
                .remote_branches
                .iter()
                .find(|b| b.full_name == "refs/remotes/origin/main")
                .map(|b| b.target_oid.as_str()),
            Some(expected_m1_oid.as_str())
        );
        assert_eq!(
            resp_2
                .refs
                .remote_branches
                .iter()
                .find(|b| b.full_name == "refs/remotes/origin/main")
                .map(|b| b.target_oid.as_str()),
            Some(expected_m2_oid.as_str())
        );

        // ------------------------------------------------------------------
        // 2. 受控前台认证：HTTP Askpass（AuthWaiting + 成功 + 零明文）与跨平台 Python SSH 替身（前后台对比 / 成功 / 等待期取消）
        // ------------------------------------------------------------------
        const AUTH_USER: &str = "turret-11i-user";
        const AUTH_PASS: &str = "turret-11i-secret-9981";
        let auth_bare = BareRemoteFixture::new("11i-http-auth");
        let seed_auth = fixture.root.join("seed-auth");
        let client_auth = fixture.root.join("client-auth");
        fs::create_dir_all(&seed_auth).expect("create seed auth dir");
        fixture.run_git_ok(&seed_auth, &["init", "--template=", "-b", "main"], false);
        fixture.run_git_ok(
            &seed_auth,
            &["config", "--local", "user.name", "Auth Seed"],
            false,
        );
        fixture.run_git_ok(
            &seed_auth,
            &["config", "--local", "user.email", "auth-seed@turret.local"],
            false,
        );
        fs::write(seed_auth.join("auth.txt"), b"v1\n").expect("write auth v1");
        fixture.run_git_ok(&seed_auth, &["add", "auth.txt"], false);
        fixture.run_git_ok(&seed_auth, &["commit", "-m", "init auth"], false);
        let auth_bare_url = auth_bare.file_url();
        fixture.run_git_ok(
            &seed_auth,
            &["remote", "add", "origin", &auth_bare_url],
            false,
        );
        fixture.run_git_ok(&seed_auth, &["push", "-u", "origin", "main"], false);

        let http_srv = LocalAuthGitHttpServer::start(
            auth_bare.path().to_path_buf(),
            iso_envs.clone(),
            AUTH_USER,
            AUTH_PASS,
        );
        fixture.run_git_ok(
            &fixture.root,
            &[
                "clone",
                &auth_bare_url,
                &strip_windows_verbatim_prefix(&client_auth).to_string_lossy(),
            ],
            false,
        );
        fixture.run_git_ok(
            &client_auth,
            &["remote", "set-url", "origin", &http_srv.url()],
            false,
        );
        fixture.run_git_ok(
            &client_auth,
            &["config", "--local", "credential.helper", ""],
            false,
        );
        fs::write(seed_auth.join("auth.txt"), b"v2-after-auth\n").expect("write auth v2");
        fixture.run_git_ok(&seed_auth, &["add", "auth.txt"], false);
        fixture.run_git_ok(&seed_auth, &["commit", "-m", "remote v2"], false);
        fixture.run_git_ok(&seed_auth, &["push", "origin", "main"], false);
        let expected_auth_oid = auth_bare.ref_oid("refs/heads/main").expect("bare auth oid");

        let auth_open = commands::repo_open_in_state(
            &state,
            client_auth.to_string_lossy().into_owned(),
            Some("win-11i-auth"),
            None,
        )
        .await
        .expect("open auth repo");
        tracked_repo_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(auth_open.repo_id.clone());
        let auth_handle = state
            .repo_manager
            .get_handle(&auth_open.repo_id)
            .expect("auth handle");

        let py = resolve_python3(&EnvFixState::new());
        let askpass_marker = fixture.root.join("askpass_11i.invoked");
        let askpass_py = fixture.root.join("askpass_11i.py");
        fs::write(
            &askpass_py,
            format!(
                "import sys\nopen({:?}, 'w').write('invoked')\nsys.stderr.write('Waiting for Askpass credentials...\\n')\nsys.stderr.flush()\nprompt = ' '.join(sys.argv[1:]).lower()\nprint({:?} if 'password' in prompt else {:?})\n",
                strip_windows_verbatim_prefix(&askpass_marker).to_string_lossy(),
                AUTH_PASS,
                AUTH_USER
            ),
        )
        .expect("write askpass_11i.py");
        let askpass_wrapper = match current_platform() {
            PlatformTarget::Windows => {
                let p = fixture.root.join("askpass_11i.cmd");
                fs::write(
                    &p,
                    format!(
                        "@echo off\r\n\"{}\" -u \"{}\" %*\r\n",
                        strip_windows_verbatim_prefix(&py).display(),
                        strip_windows_verbatim_prefix(&askpass_py).display()
                    ),
                )
                .expect("write askpass_11i.cmd");
                p
            }
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let p = fixture.root.join("askpass_11i.sh");
                fs::write(
                    &p,
                    format!(
                        "#!/bin/sh\nexec {} -u {} \"$@\"\n",
                        sh_single_quote(&py.to_string_lossy()),
                        sh_single_quote(&askpass_py.to_string_lossy())
                    ),
                )
                .expect("write askpass_11i.sh");
                set_executable_permissions(&p).expect("chmod askpass_11i.sh");
                p
            }
        };

        // 2a. NonInteractive 必须阻断 GIT_ASKPASS
        let mut envs_askpass = iso_envs.clone();
        envs_askpass.push((
            OsString::from("GIT_ASKPASS"),
            strip_windows_verbatim_prefix(&askpass_wrapper).into_os_string(),
        ));
        auth_handle.set_git_env_overrides(envs_askpass.clone());

        record_op("op-11i-auth-ni");
        let ni_err = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: auth_open.repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11i-auth-ni".to_string(),
                expected_state_version: auth_handle.latest_snapshot().state_version,
            },
            |_| {},
        )
        .await
        .expect_err("NonInteractive must block GIT_ASKPASS");
        assert_eq!(ni_err.code, AppErrorCode::AuthFailed);
        assert!(!askpass_marker.exists());

        // 2b. ForegroundInteractive 允许 GIT_ASKPASS、实际触发 AuthWaiting 帧且零密码明文泄露
        record_op("op-11i-auth-fg");
        let auth_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let af_cb = Arc::clone(&auth_frames);
        let auth_resp = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: auth_open.repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-auth-fg".to_string(),
                expected_state_version: auth_handle.latest_snapshot().state_version,
            },
            move |f| af_cb.lock().unwrap_or_else(|e| e.into_inner()).push(f),
        )
        .await
        .expect("ForegroundInteractive must invoke GIT_ASKPASS and fetch successfully");
        assert!(
            askpass_marker.exists(),
            "GIT_ASKPASS must be invoked in foreground mode"
        );
        let captured_auth_frames = auth_frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_sync_stream_invariants(&captured_auth_frames, "op-11i-auth-fg", "completed");
        assert!(
            captured_auth_frames
                .iter()
                .any(|f| matches!(f, SyncStreamFrame::AuthWaiting { .. })),
            "ForegroundInteractive Askpass fetch must emit at least one AuthWaiting frame: {captured_auth_frames:?}"
        );
        assert!(!auth_resp.diagnostic_output.contains(AUTH_PASS));
        assert!(captured_auth_frames
            .iter()
            .all(|f| !serde_json::to_string(f).unwrap_or_default().contains(AUTH_PASS)));
        assert_eq!(
            auth_resp
                .refs
                .remote_branches
                .iter()
                .find(|b| b.full_name == "refs/remotes/origin/main")
                .map(|b| b.target_oid.as_str()),
            Some(expected_auth_oid.as_str())
        );

        // 2c. 跨平台 Python 受控 SSH 传输替身（零平台跳过）：对比 NonInteractive BatchMode=yes 拒绝、
        //     ForegroundInteractive 保留交互+AuthWaiting+真实成功拉取、以及 AuthWaiting 等待期正式取消整树退出
        fs::write(seed_auth.join("auth.txt"), b"v3-over-ssh\n").expect("write auth v3");
        fixture.run_git_ok(&seed_auth, &["add", "auth.txt"], false);
        fixture.run_git_ok(&seed_auth, &["commit", "-m", "remote v3 for ssh"], false);
        fixture.run_git_ok(&seed_auth, &["push", "origin", "main"], false);
        let expected_ssh_v3_oid = auth_bare
            .ref_oid("refs/heads/main")
            .expect("bare ssh v3 oid");
        assert_ne!(expected_ssh_v3_oid, expected_auth_oid);

        let ssh_ctrl_dir = fixture.root.join("ssh-ctrl-11i");
        fs::create_dir_all(&ssh_ctrl_dir).expect("create ssh ctrl dir");
        let ssh_py_path = ssh_ctrl_dir.join("fake_ssh_11i.py");
        let ssh_cfg_path = ssh_ctrl_dir.join("ssh_cfg.json");
        let ssh_calls_log = ssh_ctrl_dir.join("ssh_calls.jsonl");
        let ssh_hang_pid_path = ssh_ctrl_dir.join("ssh_hang_pid.json");
        fs::write(&ssh_py_path, FAKE_SSH_11I_PY.as_bytes()).expect("write fake_ssh_11i.py");
        fs::write(&ssh_calls_log, b"").expect("init ssh_calls.jsonl");

        let env_for_ssh = EnvFixState::new();
        let real_git_for_ssh = strip_windows_verbatim_prefix(Path::new(
            &env_for_ssh.resolve_git_program(None),
        ))
        .to_string_lossy()
        .into_owned();
        let ssh_child_env_map: BTreeMap<String, String> = iso_envs
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let write_ssh_cfg = |mode: &str| {
            fs::write(
                &ssh_cfg_path,
                serde_json::to_vec_pretty(&json!({
                    "mode": mode,
                    "gitBin": real_git_for_ssh,
                    "bareRepoPath": strip_windows_verbatim_prefix(auth_bare.path()).to_string_lossy().into_owned(),
                    "cwd": strip_windows_verbatim_prefix(&ssh_ctrl_dir).to_string_lossy().into_owned(),
                    "callsLogPath": strip_windows_verbatim_prefix(&ssh_calls_log).to_string_lossy().into_owned(),
                    "pidMarkerPath": strip_windows_verbatim_prefix(&ssh_hang_pid_path).to_string_lossy().into_owned(),
                    "env": ssh_child_env_map,
                }))
                .expect("serialize ssh_cfg.json"),
            )
            .expect("write ssh_cfg.json");
        };
        let read_ssh_calls = || -> Vec<FakeSshCallRecord> {
            fs::read_to_string(&ssh_calls_log)
                .unwrap_or_default()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| {
                    serde_json::from_str::<FakeSshCallRecord>(l)
                        .unwrap_or_else(|e| panic!("parse ssh call '{l}': {e}"))
                })
                .collect()
        };

        let py_git = normalize_os_path(
            &strip_windows_verbatim_prefix(&py).to_string_lossy(),
            current_platform(),
        )
        .git_path;
        let ssh_py_git = normalize_os_path(
            &strip_windows_verbatim_prefix(&ssh_py_path).to_string_lossy(),
            current_platform(),
        )
        .git_path;
        let git_ssh_command = format!(
            "{} -u {}",
            sh_single_quote(&py_git),
            sh_single_quote(&ssh_py_git)
        );

        fixture.run_git_ok(
            &client_auth,
            &["remote", "add", "sshremote", "ssh://user@127.0.0.1/repo.git"],
            false,
        );
        let mut ssh_envs = iso_envs.clone();
        ssh_envs.push((
            OsString::from("GIT_SSH_COMMAND"),
            OsString::from(git_ssh_command),
        ));
        auth_handle.set_git_env_overrides(ssh_envs);

        // (i) SSH NonInteractive：必须自动注入 BatchMode=yes 并因批处理拒绝返回 AuthFailed
        write_ssh_cfg("interactive_fetch");
        let ssh_calls_before_ni = read_ssh_calls().len();
        record_op("op-11i-ssh-ni");
        let ssh_ni_err = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: auth_open.repo_id.clone(),
                remote_name: Some("sshremote".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11i-ssh-ni".to_string(),
                expected_state_version: auth_handle.latest_snapshot().state_version,
            },
            |_| {},
        )
        .await
        .expect_err("NonInteractive SSH fetch must fail when BatchMode=yes rejects auth");
        assert_eq!(ssh_ni_err.code, AppErrorCode::AuthFailed);
        let ssh_calls_after_ni = read_ssh_calls();
        assert!(
            ssh_calls_after_ni.len() > ssh_calls_before_ni,
            "NonInteractive SSH test must actually invoke controlled SSH double"
        );
        let ni_argv = &ssh_calls_after_ni.last().expect("ni ssh call").argv;
        assert!(
            ni_argv
                .iter()
                .any(|a| a.to_ascii_lowercase().contains("batchmode=yes")),
            "NonInteractive SSH argv must include BatchMode=yes, got {ni_argv:?}"
        );

        // (ii) SSH ForegroundInteractive：不得注入 BatchMode=yes，触发真实 AuthWaiting，桥接 upload-pack 真实拉取成功
        let ssh_calls_before_fg = ssh_calls_after_ni.len();
        record_op("op-11i-ssh-fg-ok");
        let ssh_fg_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let ssh_fg_cb = Arc::clone(&ssh_fg_frames);
        let ssh_fg_resp = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: auth_open.repo_id.clone(),
                remote_name: Some("sshremote".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11i-ssh-fg-ok".to_string(),
                expected_state_version: auth_handle.latest_snapshot().state_version,
            },
            move |f| ssh_fg_cb.lock().unwrap_or_else(|e| e.into_inner()).push(f),
        )
        .await
        .expect("ForegroundInteractive SSH fetch must preserve interaction and succeed");
        let ssh_calls_after_fg = read_ssh_calls();
        assert!(
            ssh_calls_after_fg.len() > ssh_calls_before_fg,
            "ForegroundInteractive SSH fetch must invoke controlled SSH double"
        );
        let fg_argv = &ssh_calls_after_fg.last().expect("fg ssh call").argv;
        assert!(
            !fg_argv
                .iter()
                .any(|a| a.to_ascii_lowercase().contains("batchmode=yes")),
            "ForegroundInteractive SSH argv must NOT inject BatchMode=yes, got {fg_argv:?}"
        );
        let captured_ssh_fg = ssh_fg_frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_sync_stream_invariants(&captured_ssh_fg, "op-11i-ssh-fg-ok", "completed");
        assert!(
            captured_ssh_fg
                .iter()
                .any(|f| matches!(f, SyncStreamFrame::AuthWaiting { .. })),
            "ForegroundInteractive SSH fetch must emit AuthWaiting frame: {captured_ssh_fg:?}"
        );
        assert_eq!(
            ssh_fg_resp
                .refs
                .remote_branches
                .iter()
                .find(|b| b.full_name == "refs/remotes/sshremote/main")
                .map(|b| b.target_oid.as_str()),
            Some(expected_ssh_v3_oid.as_str())
        );
        assert_eq!(
            fixture.run_git_ok(
                &client_auth,
                &["rev-parse", "refs/remotes/sshremote/main"],
                true
            ),
            expected_ssh_v3_oid
        );

        // (iii) SSH 前台 AuthWaiting 等待期经正式 action_dispatch 取消 -> 返回 Cancelled、流收尾 Cancelled、子进程退出无残留
        write_ssh_cfg("hang_at_auth_for_cancel");
        let ssh_cancel_op_id = "op-11i-ssh-fg-cancel".to_string();
        record_op(&ssh_cancel_op_id);
        let ssh_cancel_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let ssh_cancel_cb = Arc::clone(&ssh_cancel_frames);
        let saw_ssh_auth_wait = Arc::new(AtomicBool::new(false));
        let saw_ssh_auth_wait_cb = Arc::clone(&saw_ssh_auth_wait);
        let ssh_wait_notify = Arc::new(tokio::sync::Notify::new());
        let ssh_wait_notify_cb = Arc::clone(&ssh_wait_notify);

        let st_ssh_c = state.clone();
        let auth_repo_id_c = auth_open.repo_id.clone();
        let auth_sv_c = auth_handle.latest_snapshot().state_version;
        let op_id_c = ssh_cancel_op_id.clone();
        let ssh_cancel_task = tokio::spawn(async move {
            commands::repo_fetch_with_sink_in_state(
                &st_ssh_c,
                FetchRequest {
                    repo_id: auth_repo_id_c,
                    remote_name: Some("sshremote".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: op_id_c,
                    expected_state_version: auth_sv_c,
                },
                move |f| {
                    let is_auth_wait = matches!(f, SyncStreamFrame::AuthWaiting { .. });
                    ssh_cancel_cb
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(f);
                    if is_auth_wait && !saw_ssh_auth_wait_cb.swap(true, Ordering::SeqCst) {
                        ssh_wait_notify_cb.notify_one();
                    }
                },
            )
            .await
        });

        // 同步等待 AuthWaiting，同时检测任务若提前失败则立即暴露真实错误而非干等超时
        let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !saw_ssh_auth_wait.load(Ordering::SeqCst) {
            if ssh_cancel_task.is_finished() {
                let early = ssh_cancel_task
                    .await
                    .expect("join early-exited ssh cancel task");
                panic!(
                    "SSH cancel fetch task exited before emitting AuthWaiting: result={early:?}, frames={:?}, ssh_calls={:?}",
                    ssh_cancel_frames.lock().unwrap_or_else(|e| e.into_inner()),
                    read_ssh_calls()
                );
            }
            assert!(
                tokio::time::Instant::now() < wait_deadline,
                "timed out waiting for SSH AuthWaiting frame before cancel; frames={:?}, ssh_calls={:?}",
                ssh_cancel_frames.lock().unwrap_or_else(|e| e.into_inner()),
                read_ssh_calls()
            );
            let _ = tokio::time::timeout(Duration::from_millis(50), ssh_wait_notify.notified()).await;
        }
        commands::action_dispatch_in_state(
            &state,
            format!("operation.cancel:{ssh_cancel_op_id}"),
            Some(auth_open.repo_id.clone()),
            Some("win-11i-auth"),
            None,
        )
        .await
        .expect("dispatch formal operation.cancel during SSH AuthWaiting");

        let ssh_cancel_err = ssh_cancel_task
            .await
            .expect("join cancelled ssh fetch task")
            .expect_err("cancelled SSH fetch must return Cancelled error");
        assert_eq!(ssh_cancel_err.code, AppErrorCode::Cancelled);
        let captured_ssh_cancel = ssh_cancel_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_sync_stream_invariants(&captured_ssh_cancel, &ssh_cancel_op_id, "cancelled");
        assert!(captured_ssh_cancel
            .iter()
            .any(|f| matches!(f, SyncStreamFrame::AuthWaiting { .. })));

        let hang_pid: FakeSshHangPid = serde_json::from_slice(
            &fs::read(&ssh_hang_pid_path).expect("read ssh hang pid marker"),
        )
        .expect("parse ssh hang pid marker");
        let ssh_reap_deadline = Instant::now() + Duration::from_secs(2);
        while is_process_alive(hang_pid.pid) && Instant::now() < ssh_reap_deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !is_process_alive(hang_pid.pid),
            "controlled SSH child process must exit after cancel"
        );

        // ------------------------------------------------------------------
        // 3. 11D R2 收敛联验：同路径 fs::rename 物理仓库替换交付漂移拦截（纯净 request_id、零原生开窗、原会话完整回收）
        // ------------------------------------------------------------------
        let (_bare_drift, _seed_drift, drift_url) =
            create_seeded_bare_remote(&fixture, "drift-src", false);
        let (_bare_imp, _seed_imp, imp_url) =
            create_seeded_bare_remote(&fixture, "drift-impostor", false);
        let drift_target = fixture.root.join("drift-delivered");
        let drift_moved_aside = fixture.root.join("drift-delivered-original-aside");
        let drift_impostor_staging = fixture.root.join("drift-impostor-staging");
        fixture.run_git_ok(
            &fixture.root,
            &[
                "clone",
                &imp_url,
                &strip_windows_verbatim_prefix(&drift_impostor_staging).to_string_lossy(),
            ],
            false,
        );

        let drift_clone = commands::repo_clone_with_sink_in_state(
            &state,
            CloneRepoRequest {
                remote_url: drift_url,
                target_path: drift_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11i-drift-clone".to_string(),
            },
            |_| {},
        )
        .await
        .expect("clone drift source");
        let drift_expected_id = drift_clone.repo_id.expect("drift repo id");
        // I-R2-P1-08 恢复断言：漂移克隆交付回执 worktree_path 必须存在且非空
        let drift_wt = drift_clone.worktree_path.expect("drift wt");
        assert!(
            !drift_wt.is_empty(),
            "drift clone response worktree_path must be non-empty"
        );
        tracked_repo_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(drift_expected_id.clone());

        // 同路径物理替换：把原交付仓移走，把另一独立物理仓库移入完全相同的路径（路径派生 repoId 不变，但物理 FileIdentity 已变）
        fs::rename(&drift_target, &drift_moved_aside).expect("move original delivered repo aside");
        fs::rename(&drift_impostor_staging, &drift_target)
            .expect("swap impostor repo onto identical delivered path");

        let native_win_count = Arc::new(AtomicUsize::new(0));
        let native_win_cb = Arc::clone(&native_win_count);
        let drift_err = focus_or_open_repo_in_state_with_window_creator(
            &state,
            WindowFocusRequest {
                path: drift_target.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-never-created".to_string()),
                request_id: "clone-open-drift".to_string(),
            },
            move |_, _| {
                let c = Arc::clone(&native_win_cb);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await
        .expect_err("I-R1-P1-04/P1-05: same-path physical repo swap must fail before native window creation");
        assert_eq!(drift_err.code, AppErrorCode::StaleState);
        let drift_details = drift_err
            .details
            .as_ref()
            .expect("drift rejection must attach structured details");
        assert_eq!(
            drift_details.get("reason").and_then(|v| v.as_str()),
            Some("clone_delivery_repo_id_mismatch"),
            "same-path physical replacement must report clone_delivery_repo_id_mismatch: {drift_err:?}"
        );
        assert_eq!(
            drift_details
                .get("physicalIdentityDrifted")
                .and_then(|v| v.as_bool()),
            Some(true),
            "same-path physical replacement must explicitly flag physicalIdentityDrifted=true: {drift_err:?}"
        );
        assert_eq!(
            drift_details.get("operationId").and_then(|v| v.as_str()),
            Some("op-11i-drift-clone")
        );
        assert_eq!(
            drift_details.get("expectedRepoId").and_then(|v| v.as_str()),
            Some(drift_expected_id.as_str())
        );
        assert_eq!(
            drift_details.get("actualRepoId").and_then(|v| v.as_str()),
            Some(drift_expected_id.as_str())
        );
        assert_eq!(native_win_count.load(Ordering::SeqCst), 0);
        assert!(
            state.repo_manager.get_handle(&drift_expected_id).is_err(),
            "stale clone delivery session must be completely closed and recycled on rejection"
        );

        // 书签列表摘要刷新在后台非交互策略下正常返回且不污染诱饵
        let bm_final = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks with summaries");
        assert!(!bm_final.recents.is_empty());

        let _ = commands::repo_close_in_state(&state, r1).await;
        let _ = commands::repo_close_in_state(&state, r2).await;
        let _ = commands::repo_close_in_state(&state, auth_open.repo_id).await;
    });

    for repo_id in tracked_repo_ids
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
    {
        assert_eq!(
            active_sync_operation_count_for_repo(repo_id),
            0,
            "sync operations must be zero for repo '{repo_id}'"
        );
    }
    for op_id in tracked_op_ids
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
    {
        assert!(
            !is_sync_operation_active(op_id),
            "sync operation '{op_id}' must not remain active"
        );
    }
    fixture.assert_isolated_unchanged();
}
