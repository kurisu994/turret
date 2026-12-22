//! M1.1 波次 11P 集成测试夹具：多仓窗口注册桩、真实本地裸仓、双克隆分叉冲突、慢速可取消传输与隔离 Git 配置
//!
//! 全部夹具均隔离 `HOME`、`USERPROFILE`、`XDG_CONFIG_HOME`、`GIT_CONFIG_GLOBAL` 与 `GIT_CONFIG_NOSYSTEM=1`，
//! 绝不触碰宿主 `~/.gitconfig`，零平台条件编译分支，Drop 时自动回收临时目录。

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use turret_lib::env_fix::{CancellationToken, EnvFixState, ProcessRunner};
use turret_lib::ipc::{
    is_allowed_repo_identity_git_key, CloneCleanupStatus, ClonePhase,
    CloneProgressStreamAccumulator, CloneTerminalKind, ParsedCloneProgress, RepoSnapshot,
    WindowFocusOutcome, WindowFocusRequest, WindowFocusResponse,
};
use turret_lib::platform::{
    build_git_command_spec, build_std_command_os, current_platform, default_git_program,
    is_executable_file, is_process_alive, normalize_os_path, strip_inherited_git_env, AuthMode,
    ExclusiveTempDir, OsCommandSpec, PathResolutionMode, PlatformTarget,
};

const M11_BASE_COMMIT_TIMESTAMP: i64 = 1_720_000_000;
const SLOW_CLONE_OWNER_MARKER_FILE: &str = ".turret-clone-owner.json";
const SLOW_FIXTURE_BLOB_COUNT: usize = 8;

static NEXT_STAGING_NONCE: AtomicU64 = AtomicU64::new(1);

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

/// 剥离 Windows 扩展长度前缀 `\\?\` / `\\?\UNC\`（纯字符串处理，零平台条件编译）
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

/// 将本地路径规范化为正斜杠字符串（剥离 Windows 扩展前缀，供 Git CLI 与 shell 安全使用）
fn path_to_git_string(path: &Path) -> String {
    let cleaned = strip_windows_verbatim_prefix(path);
    normalize_os_path(&cleaned.to_string_lossy(), current_platform()).git_path
}

/// 将本地绝对路径编码为跨平台安全的 `file://` URL
fn path_to_file_url(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cleaned = strip_windows_verbatim_prefix(&resolved);
    let raw = cleaned.to_string_lossy().replace('\\', "/");

    let mut encoded = String::with_capacity(raw.len() + 16);
    for &byte in raw.as_bytes() {
        let keep =
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if keep {
            encoded.push(byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }

    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// 夹具统一隔离的 Git 运行环境（隔离 `HOME`、`USERPROFILE`、`XDG_CONFIG_HOME` 与全局/系统 Git 配置）
#[derive(Debug, Clone)]
struct IsolatedGitEnv {
    global_gitconfig: PathBuf,
    system_gitconfig: PathBuf,
    home_dir: PathBuf,
    xdg_config_home: PathBuf,
}

impl IsolatedGitEnv {
    /// 在夹具临时根目录下创建独立隔离的 `HOME`、`XDG_CONFIG_HOME` 与全局/系统配置文件
    fn create_under(root_dir: &Path, global_gitconfig_bytes: &[u8]) -> Self {
        let global_gitconfig = root_dir.join("isolated-global.gitconfig");
        let system_gitconfig = root_dir.join("isolated-system.gitconfig");
        let home_dir = root_dir.join("isolated-home");
        let xdg_config_home = root_dir.join("isolated-xdg-config");

        fs::create_dir_all(&home_dir).expect("create isolated HOME directory");
        fs::create_dir_all(&xdg_config_home).expect("create isolated XDG_CONFIG_HOME directory");
        fs::write(&global_gitconfig, global_gitconfig_bytes)
            .expect("create isolated global gitconfig");
        fs::write(&system_gitconfig, b"").expect("create isolated system gitconfig");

        Self {
            global_gitconfig,
            system_gitconfig,
            home_dir,
            xdg_config_home,
        }
    }

    /// 将全部隔离配置与目录环境变量应用到指定子进程命令
    fn apply_to_command(&self, cmd: &mut Command) {
        strip_inherited_git_env(cmd);
        cmd.env("HOME", &self.home_dir);
        cmd.env("USERPROFILE", &self.home_dir);
        cmd.env("XDG_CONFIG_HOME", &self.xdg_config_home);
        cmd.env("GIT_DEFAULT_HASH", "sha1");
        cmd.env("GIT_CONFIG_GLOBAL", &self.global_gitconfig);
        cmd.env("GIT_CONFIG_SYSTEM", &self.system_gitconfig);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GCM_INTERACTIVE", "never");
        cmd.env("GIT_ASKPASS", "");
        cmd.env("SSH_ASKPASS", "");
    }
}

/// 构造隔离宿主全局/系统配置与 `HOME`/`XDG_CONFIG_HOME` 的 Git 命令
fn build_isolated_git_command(cwd: &Path, env: &IsolatedGitEnv, args: &[&str]) -> Command {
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
        cwd: Some(cwd.to_path_buf()),
        policy: template_spec.policy,
    };
    let mut cmd = build_std_command_os(&os_spec);
    env.apply_to_command(&mut cmd);
    cmd
}

/// 执行隔离 Git 命令并断言退出码成功
fn run_git_ok(cmd: &mut Command, label: &str) -> Output {
    let output = cmd
        .output()
        .unwrap_or_else(|err| panic!("failed to execute git ({label}): {err}"));
    assert!(
        output.status.success(),
        "git command failed ({label}):\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// 在给定目录执行带默认分支的 `git init`（兼容不支持 `-b` 的极旧 Git）
fn init_git_repo_with_branch(dir: &Path, bare: bool, default_branch: &str, env: &IsolatedGitEnv) {
    let mut init_args = vec!["init", "--template="];
    if bare {
        init_args.push("--bare");
    }
    init_args.push("-b");
    init_args.push(default_branch);

    let out = build_isolated_git_command(dir, env, &init_args)
        .output()
        .expect("spawn git init");
    if out.status.success() {
        return;
    }

    let mut fallback_args = vec!["init", "--template="];
    if bare {
        fallback_args.push("--bare");
    }
    let mut fallback_cmd = build_isolated_git_command(dir, env, &fallback_args);
    run_git_ok(&mut fallback_cmd, "fallback git init");

    let head_ref = format!("refs/heads/{default_branch}");
    let mut sym_cmd = build_isolated_git_command(dir, env, &["symbolic-ref", "HEAD", &head_ref]);
    run_git_ok(&mut sym_cmd, "git symbolic-ref HEAD");
}

/// 配置工作区本地隔离设置，确保不受宿主签名或全局 Hook 影响
fn configure_local_worktree_isolation(
    repo_dir: &Path,
    user_name: &str,
    user_email: &str,
    env: &IsolatedGitEnv,
) {
    let hooks_dir = repo_dir.join(".git").join("hooks");
    fs::create_dir_all(&hooks_dir).expect("create isolated hooks directory");
    let canonical_hooks = fs::canonicalize(&hooks_dir).expect("canonicalize isolated hooks dir");
    let hooks_git_path = path_to_git_string(&canonical_hooks);

    let pairs = [
        ("user.name", user_name),
        ("user.email", user_email),
        ("user.useConfigOnly", "false"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
        ("core.autocrlf", "false"),
        ("core.fsmonitor", "false"),
        ("core.untrackedCache", "false"),
        ("core.hooksPath", hooks_git_path.as_str()),
        ("pull.rebase", "false"),
    ];
    for (key, value) in pairs {
        let mut cmd = build_isolated_git_command(repo_dir, env, &["config", "--local", key, value]);
        run_git_ok(&mut cmd, &format!("set local config {key}"));
    }
}

/// 在工作区内按相对路径安全写入文件（自动创建父目录，拒绝路径穿越）
fn write_worktree_file(repo_dir: &Path, rel_path: &str, content: &[u8]) {
    let rel = Path::new(rel_path);
    assert!(
        !rel.is_absolute()
            && !rel
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::RootDir)),
        "fixture file path must be relative without '..': {rel_path}"
    );
    let full = repo_dir.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs for fixture file");
    }
    fs::write(&full, content).expect("write fixture file");
}

/// 纯标准库实现的 SHA-256 哈希摘要（用于宿主 `~/.gitconfig` 只读审计，绝不暴露原文）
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

// ============================================================================
// 1. MultiRepoWindowStub：多仓窗口注册桩
// ============================================================================

/// 规范化后的仓库身份路径集合（工作区根、Git 目录及去重键）
#[derive(Debug, Clone, PartialEq, Eq)]
struct CanonicalRepoIdentity {
    dedup_key: String,
    canonical_worktree_path: String,
    canonical_git_dir_path: String,
}

fn is_bare_git_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// 纯词法路径规范化（用于磁盘尚不存在的虚拟路径别名去重）
fn lexical_normalize_path(raw: &str) -> String {
    let unified = raw.trim().replace('\\', "/");
    let has_leading_slash = unified.starts_with('/');
    let mut drive_prefix: Option<String> = None;
    let mut parts: Vec<&str> = Vec::new();

    for (idx, seg) in unified.split('/').enumerate() {
        if idx == 0 && seg.len() == 2 && seg.as_bytes()[1] == b':' {
            drive_prefix = Some(seg.to_string());
            continue;
        }
        match seg {
            "" | "." => {}
            ".." => {
                if !parts.is_empty() && parts.last() != Some(&"..") {
                    parts.pop();
                } else if !has_leading_slash && drive_prefix.is_none() {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }

    let joined = parts.join("/");
    if let Some(prefix) = drive_prefix {
        if joined.is_empty() {
            format!("{prefix}/")
        } else {
            format!("{prefix}/{joined}")
        }
    } else if has_leading_slash {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// 解析 `.git` 文件（linked worktree / submodule gitfile）指向的真实 gitdir
fn parse_gitfile_dir(worktree_dir: &Path, gitfile: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(gitfile).ok()?;
    let first_line = raw.lines().next()?.trim();
    let target = first_line.strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let target_path = Path::new(target);
    let combined = if target_path.is_absolute() {
        target_path.to_path_buf()
    } else {
        worktree_dir.join(target_path)
    };
    Some(fs::canonicalize(&combined).unwrap_or(combined))
}

/// 将任意工作区路径、子路径或 `.git` 路径规范化为统一的仓库去重身份
fn resolve_canonical_repo_identity(raw_path: &str) -> Result<CanonicalRepoIdentity, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("repository path must not be empty".to_string());
    }

    let path = Path::new(trimmed);
    let (worktree_str, git_dir_str) = if fs::symlink_metadata(path).is_ok() {
        let canonical = fs::canonicalize(path)
            .map(|p| strip_windows_verbatim_prefix(&p))
            .map_err(|err| format!("failed to canonicalize path '{trimmed}': {err}"))?;

        let start_dir = if canonical.is_file() {
            canonical
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| canonical.clone())
        } else {
            canonical.clone()
        };

        let mut dot_git_dir: Option<PathBuf> = None;
        for ancestor in start_dir.ancestors() {
            if ancestor
                .file_name()
                .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(".git"))
            {
                dot_git_dir = Some(ancestor.to_path_buf());
                break;
            }
        }

        if let Some(git_dir) = dot_git_dir {
            let worktree = git_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| git_dir.clone());
            (
                normalize_os_path(&worktree.to_string_lossy(), current_platform()).git_path,
                normalize_os_path(&git_dir.to_string_lossy(), current_platform()).git_path,
            )
        } else {
            let mut located: Option<(PathBuf, PathBuf)> = None;
            for ancestor in start_dir.ancestors() {
                let candidate_dot_git = ancestor.join(".git");
                if candidate_dot_git.is_dir() {
                    let canon_git = fs::canonicalize(&candidate_dot_git)
                        .map(|p| strip_windows_verbatim_prefix(&p))
                        .unwrap_or(candidate_dot_git);
                    located = Some((ancestor.to_path_buf(), canon_git));
                    break;
                }
                if candidate_dot_git.is_file() {
                    let canon_git = parse_gitfile_dir(ancestor, &candidate_dot_git)
                        .map(|p| strip_windows_verbatim_prefix(&p))
                        .unwrap_or(candidate_dot_git);
                    located = Some((ancestor.to_path_buf(), canon_git));
                    break;
                }
                if is_bare_git_dir(ancestor) {
                    located = Some((ancestor.to_path_buf(), ancestor.to_path_buf()));
                    break;
                }
            }

            let (wt, gd) = located.unwrap_or_else(|| (start_dir.clone(), start_dir.join(".git")));
            (
                normalize_os_path(&wt.to_string_lossy(), current_platform()).git_path,
                normalize_os_path(&gd.to_string_lossy(), current_platform()).git_path,
            )
        }
    } else {
        let normalized = lexical_normalize_path(trimmed);
        let segments: Vec<&str> = normalized.split('/').collect();
        if let Some(dot_git_pos) = segments
            .iter()
            .position(|seg| seg.eq_ignore_ascii_case(".git"))
        {
            let wt_joined = segments[..dot_git_pos].join("/");
            let wt = if wt_joined.is_empty() && normalized.starts_with('/') {
                "/".to_string()
            } else {
                wt_joined
            };
            let gd = if wt == "/" {
                "/.git".to_string()
            } else {
                format!("{wt}/.git")
            };
            (wt, gd)
        } else {
            let wt = normalized.trim_end_matches('/').to_string();
            let wt = if wt.is_empty() { "/".to_string() } else { wt };
            let gd = if wt == "/" {
                "/.git".to_string()
            } else {
                format!("{wt}/.git")
            };
            (wt, gd)
        }
    };

    let dedup_key = if current_platform() == PlatformTarget::Windows {
        git_dir_str.to_ascii_lowercase()
    } else {
        git_dir_str.clone()
    };

    Ok(CanonicalRepoIdentity {
        dedup_key,
        canonical_worktree_path: worktree_str,
        canonical_git_dir_path: git_dir_str,
    })
}

/// 已打开多仓窗口槽位元数据
#[derive(Debug, Clone)]
pub struct WindowSlotRecord {
    pub window_label: String,
    pub repo_id: String,
    pub canonical_worktree_path: String,
    pub canonical_git_dir_path: String,
    pub subscription_id: u64,
    pub focus_count: u64,
    pub snapshot: Option<RepoSnapshot>,
}

/// 并发打开占位槽位元数据
#[derive(Debug, Clone)]
struct OpeningSlotRecord {
    window_label: String,
    repo_id: String,
    canonical_worktree_path: String,
    canonical_git_dir_path: String,
    request_id: String,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
enum WindowSlotEntry {
    Opening(OpeningSlotRecord),
    Open(WindowSlotRecord),
}

#[derive(Debug, Default)]
struct MultiRepoWindowStubInner {
    next_seq: u64,
    next_window_label_seq: u64,
    next_subscription_id: u64,
    slots_by_key: HashMap<String, WindowSlotEntry>,
    key_by_window_label: HashMap<String, String>,
    key_by_repo_id: HashMap<String, String>,
    active_subscriptions: HashSet<u64>,
}

impl MultiRepoWindowStubInner {
    /// 分配唯一仓库 ID 与窗口标签；自动分配窗口标签时循环查重并跳过已被占用的标签
    fn allocate_ids(&mut self, preferred_window_label: Option<&str>) -> (String, String) {
        let repo_id = loop {
            self.next_seq += 1;
            let candidate = format!("repo-m11-{}", self.next_seq);
            if !self.key_by_repo_id.contains_key(&candidate) {
                break candidate;
            }
        };

        let preferred = preferred_window_label
            .map(str::trim)
            .filter(|s| !s.is_empty() && !self.key_by_window_label.contains_key(*s));
        let window_label = match preferred {
            Some(label) => label.to_string(),
            None => loop {
                self.next_window_label_seq += 1;
                let candidate = format!("repo-window-{}", self.next_window_label_seq);
                if !self.key_by_window_label.contains_key(&candidate) {
                    break candidate;
                }
            },
        };
        (window_label, repo_id)
    }

    fn allocate_subscription(&mut self) -> u64 {
        self.next_subscription_id += 1;
        let id = self.next_subscription_id;
        self.active_subscriptions.insert(id);
        id
    }

    fn resolve_key(&self, key_or_path: &str) -> Result<String, String> {
        let trimmed = key_or_path.trim();
        if self.slots_by_key.contains_key(trimmed) {
            return Ok(trimmed.to_string());
        }
        if let Some(key) = self.key_by_repo_id.get(trimmed) {
            return Ok(key.clone());
        }
        if let Some(key) = self.key_by_window_label.get(trimmed) {
            return Ok(key.clone());
        }
        Ok(resolve_canonical_repo_identity(trimmed)?.dedup_key)
    }

    fn remove_by_key(&mut self, key: &str) -> bool {
        let Some(entry) = self.slots_by_key.remove(key) else {
            return false;
        };
        match entry {
            WindowSlotEntry::Opening(opening) => {
                self.key_by_window_label.remove(&opening.window_label);
                self.key_by_repo_id.remove(&opening.repo_id);
            }
            WindowSlotEntry::Open(open) => {
                self.key_by_window_label.remove(&open.window_label);
                self.key_by_repo_id.remove(&open.repo_id);
                self.active_subscriptions.remove(&open.subscription_id);
            }
        }
        true
    }
}

/// 多仓窗口注册桩：模拟同仓别名去重聚焦、并发打开占位、请求归属校验与关闭释放
#[derive(Debug, Default)]
pub struct MultiRepoWindowStub {
    inner: Mutex<MultiRepoWindowStubInner>,
}

impl MultiRepoWindowStub {
    /// 创建空的多仓窗口注册桩实例
    pub fn new() -> Self {
        Self::default()
    }

    /// 计算路径在注册桩中使用的规范化去重键
    pub fn canonical_key_for_path(&self, path: &Path) -> Result<String, String> {
        Ok(resolve_canonical_repo_identity(&path.to_string_lossy())?.dedup_key)
    }

    /// 聚焦已有窗口或为新仓库直接分配独立窗口并登记订阅句柄
    pub fn focus_or_open(
        &self,
        request: &WindowFocusRequest,
    ) -> Result<WindowFocusResponse, String> {
        let identity = resolve_canonical_repo_identity(&request.path)?;
        let mut guard = lock_unpoisoned(&self.inner);

        if let Some(existing) = guard.slots_by_key.get_mut(&identity.dedup_key) {
            return match existing {
                WindowSlotEntry::Open(slot) => {
                    slot.focus_count += 1;
                    Ok(WindowFocusResponse {
                        outcome: WindowFocusOutcome::FocusedExisting,
                        window_label: slot.window_label.clone(),
                        repo_id: slot.repo_id.clone(),
                        canonical_worktree_path: slot.canonical_worktree_path.clone(),
                        canonical_git_dir_path: slot.canonical_git_dir_path.clone(),
                        snapshot: slot.snapshot.clone(),
                    })
                }
                WindowSlotEntry::Opening(opening) => Ok(WindowFocusResponse {
                    outcome: WindowFocusOutcome::ReservedConcurrent,
                    window_label: opening.window_label.clone(),
                    repo_id: opening.repo_id.clone(),
                    canonical_worktree_path: opening.canonical_worktree_path.clone(),
                    canonical_git_dir_path: opening.canonical_git_dir_path.clone(),
                    snapshot: None,
                }),
            };
        }

        let (window_label, repo_id) = guard.allocate_ids(request.preferred_window_label.as_deref());
        let subscription_id = guard.allocate_subscription();
        let slot = WindowSlotRecord {
            window_label: window_label.clone(),
            repo_id: repo_id.clone(),
            canonical_worktree_path: identity.canonical_worktree_path.clone(),
            canonical_git_dir_path: identity.canonical_git_dir_path.clone(),
            subscription_id,
            focus_count: 1,
            snapshot: None,
        };

        guard
            .key_by_window_label
            .insert(window_label.clone(), identity.dedup_key.clone());
        guard
            .key_by_repo_id
            .insert(repo_id.clone(), identity.dedup_key.clone());
        guard
            .slots_by_key
            .insert(identity.dedup_key, WindowSlotEntry::Open(slot));

        Ok(WindowFocusResponse {
            outcome: WindowFocusOutcome::OpenedNew,
            window_label,
            repo_id,
            canonical_worktree_path: identity.canonical_worktree_path,
            canonical_git_dir_path: identity.canonical_git_dir_path,
            snapshot: None,
        })
    }

    /// 两阶段开窗第 1 步：登记并发打开占位并绑定 `request_id`，后续同仓并发请求均返回 `ReservedConcurrent`
    pub fn reserve_opening(
        &self,
        request: &WindowFocusRequest,
    ) -> Result<WindowFocusResponse, String> {
        let req_id = request.request_id.trim();
        if req_id.is_empty() {
            return Err("reserve_opening requires a non-empty request_id".to_string());
        }

        let identity = resolve_canonical_repo_identity(&request.path)?;
        let mut guard = lock_unpoisoned(&self.inner);

        if let Some(existing) = guard.slots_by_key.get_mut(&identity.dedup_key) {
            return match existing {
                WindowSlotEntry::Open(slot) => {
                    slot.focus_count += 1;
                    Ok(WindowFocusResponse {
                        outcome: WindowFocusOutcome::FocusedExisting,
                        window_label: slot.window_label.clone(),
                        repo_id: slot.repo_id.clone(),
                        canonical_worktree_path: slot.canonical_worktree_path.clone(),
                        canonical_git_dir_path: slot.canonical_git_dir_path.clone(),
                        snapshot: slot.snapshot.clone(),
                    })
                }
                WindowSlotEntry::Opening(opening) => Ok(WindowFocusResponse {
                    outcome: WindowFocusOutcome::ReservedConcurrent,
                    window_label: opening.window_label.clone(),
                    repo_id: opening.repo_id.clone(),
                    canonical_worktree_path: opening.canonical_worktree_path.clone(),
                    canonical_git_dir_path: opening.canonical_git_dir_path.clone(),
                    snapshot: None,
                }),
            };
        }

        let (window_label, repo_id) = guard.allocate_ids(request.preferred_window_label.as_deref());
        let opening = OpeningSlotRecord {
            window_label: window_label.clone(),
            repo_id: repo_id.clone(),
            canonical_worktree_path: identity.canonical_worktree_path.clone(),
            canonical_git_dir_path: identity.canonical_git_dir_path.clone(),
            request_id: req_id.to_string(),
        };

        guard
            .key_by_window_label
            .insert(window_label.clone(), identity.dedup_key.clone());
        guard
            .key_by_repo_id
            .insert(repo_id.clone(), identity.dedup_key.clone());
        guard
            .slots_by_key
            .insert(identity.dedup_key, WindowSlotEntry::Opening(opening));

        Ok(WindowFocusResponse {
            outcome: WindowFocusOutcome::OpenedNew,
            window_label,
            repo_id,
            canonical_worktree_path: identity.canonical_worktree_path,
            canonical_git_dir_path: identity.canonical_git_dir_path,
            snapshot: None,
        })
    }

    /// 两阶段开窗第 2 步：核对 `request_id` 归属后将占位提交为已打开窗口，拒绝旧请求或错配请求
    pub fn complete_open(
        &self,
        key_or_path: &str,
        request_id: &str,
        snapshot: Option<RepoSnapshot>,
    ) -> Result<WindowFocusResponse, String> {
        let req_id = request_id.trim();
        if req_id.is_empty() {
            return Err("complete_open requires a non-empty request_id".to_string());
        }

        let mut guard = lock_unpoisoned(&self.inner);
        let key = guard.resolve_key(key_or_path)?;

        let opening = match guard.slots_by_key.get(&key) {
            Some(WindowSlotEntry::Opening(rec)) => {
                if rec.request_id != req_id {
                    return Err(format!(
                        "stale or mismatched request_id for complete_open on '{key}': expected '{}', got '{req_id}'",
                        rec.request_id
                    ));
                }
                rec.clone()
            }
            Some(WindowSlotEntry::Open(_)) => {
                return Err(format!("window slot '{key}' is already open"));
            }
            None => {
                return Err(format!(
                    "no opening reservation found for '{key}' (stale request_id '{req_id}')"
                ));
            }
        };

        let subscription_id = guard.allocate_subscription();
        let open_slot = WindowSlotRecord {
            window_label: opening.window_label.clone(),
            repo_id: opening.repo_id.clone(),
            canonical_worktree_path: opening.canonical_worktree_path.clone(),
            canonical_git_dir_path: opening.canonical_git_dir_path.clone(),
            subscription_id,
            focus_count: 1,
            snapshot: snapshot.clone(),
        };
        guard
            .slots_by_key
            .insert(key, WindowSlotEntry::Open(open_slot));

        Ok(WindowFocusResponse {
            outcome: WindowFocusOutcome::OpenedNew,
            window_label: opening.window_label,
            repo_id: opening.repo_id,
            canonical_worktree_path: opening.canonical_worktree_path,
            canonical_git_dir_path: opening.canonical_git_dir_path,
            snapshot,
        })
    }

    /// 开窗失败时核对 `request_id` 归属并回收占位槽位，拒绝旧请求或错配请求（绝不误撤新占位）
    pub fn abort_open(&self, key_or_path: &str, request_id: &str) -> Result<bool, String> {
        let req_id = request_id.trim();
        if req_id.is_empty() {
            return Err("abort_open requires a non-empty request_id".to_string());
        }

        let mut guard = lock_unpoisoned(&self.inner);
        let key = guard.resolve_key(key_or_path)?;
        match guard.slots_by_key.get(&key) {
            Some(WindowSlotEntry::Opening(rec)) => {
                if rec.request_id != req_id {
                    return Err(format!(
                        "stale or mismatched request_id for abort_open on '{key}': expected '{}', got '{req_id}'",
                        rec.request_id
                    ));
                }
                Ok(guard.remove_by_key(&key))
            }
            Some(WindowSlotEntry::Open(_)) => Err(format!(
                "cannot abort_open on already opened window '{key}'"
            )),
            None => Err(format!(
                "no opening reservation found for '{key}' (stale request_id '{req_id}')"
            )),
        }
    }

    /// 按窗口标签关闭窗口并释放对应槽位与订阅句柄
    pub fn close_window(&self, window_label: &str) -> bool {
        let mut guard = lock_unpoisoned(&self.inner);
        let Some(key) = guard.key_by_window_label.get(window_label.trim()).cloned() else {
            return false;
        };
        guard.remove_by_key(&key)
    }

    /// 按仓库 ID 关闭窗口并释放对应槽位与订阅句柄
    pub fn close_repo(&self, repo_id: &str) -> bool {
        let mut guard = lock_unpoisoned(&self.inner);
        let Some(key) = guard.key_by_repo_id.get(repo_id.trim()).cloned() else {
            return false;
        };
        guard.remove_by_key(&key)
    }

    /// 返回当前已打开窗口数量（不含打开中占位）
    pub fn active_window_count(&self) -> usize {
        let guard = lock_unpoisoned(&self.inner);
        guard
            .slots_by_key
            .values()
            .filter(|entry| matches!(entry, WindowSlotEntry::Open(_)))
            .count()
    }

    /// 返回当前处于打开中并发占位的槽位数量
    pub fn opening_reservation_count(&self) -> usize {
        let guard = lock_unpoisoned(&self.inner);
        guard
            .slots_by_key
            .values()
            .filter(|entry| matches!(entry, WindowSlotEntry::Opening(_)))
            .count()
    }

    /// 返回当前活跃窗口事件订阅句柄数量
    pub fn active_subscription_count(&self) -> usize {
        lock_unpoisoned(&self.inner).active_subscriptions.len()
    }

    /// 查询指定窗口当前的聚焦累计次数
    pub fn focus_count_for_window(&self, window_label: &str) -> u64 {
        let guard = lock_unpoisoned(&self.inner);
        let Some(key) = guard.key_by_window_label.get(window_label.trim()) else {
            return 0;
        };
        match guard.slots_by_key.get(key) {
            Some(WindowSlotEntry::Open(slot)) => slot.focus_count,
            _ => 0,
        }
    }

    /// 查询指定仓库当前绑定的窗口标签
    pub fn window_label_for_repo(&self, repo_id: &str) -> Option<String> {
        let guard = lock_unpoisoned(&self.inner);
        let key = guard.key_by_repo_id.get(repo_id.trim())?;
        match guard.slots_by_key.get(key)? {
            WindowSlotEntry::Open(slot) => Some(slot.window_label.clone()),
            WindowSlotEntry::Opening(opening) => Some(opening.window_label.clone()),
        }
    }
}

// ============================================================================
// 2. BareRemoteFixture：隔离本地真实裸远端夹具
// ============================================================================

/// 在隔离临时目录中通过真实 `git init --bare` 创建的本地远端夹具（Drop 自动回收）
pub struct BareRemoteFixture {
    _root_guard: ExclusiveTempDir,
    root_dir: PathBuf,
    bare_dir: PathBuf,
    git_env: IsolatedGitEnv,
    default_branch: String,
}

impl BareRemoteFixture {
    /// 使用默认分支 `main` 创建隔离本地裸远端仓库
    pub fn new(label: &str) -> Self {
        Self::with_default_branch(label, "main")
    }

    /// 使用指定默认分支创建隔离本地裸远端仓库
    pub fn with_default_branch(label: &str, default_branch: &str) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-m11-bare-{label}"));
        let root_dir = root_guard.path().to_path_buf();
        let bare_dir = root_dir.join("origin.git");
        let git_env = IsolatedGitEnv::create_under(&root_dir, b"");

        fs::create_dir_all(&bare_dir).expect("create bare remote directory");
        init_git_repo_with_branch(&bare_dir, true, default_branch, &git_env);

        Self {
            _root_guard: root_guard,
            root_dir,
            bare_dir,
            git_env,
            default_branch: default_branch.to_string(),
        }
    }

    /// 返回裸仓目录路径
    pub fn path(&self) -> &Path {
        &self.bare_dir
    }

    /// 返回隔离临时根目录路径（便于测试 Drop 清理验证）
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// 返回隔离 `HOME` 子目录路径
    pub fn isolated_home_dir(&self) -> &Path {
        &self.git_env.home_dir
    }

    /// 返回隔离 `XDG_CONFIG_HOME` 子目录路径
    pub fn isolated_xdg_config_home(&self) -> &Path {
        &self.git_env.xdg_config_home
    }

    /// 返回裸仓默认分支名
    pub fn default_branch(&self) -> &str {
        &self.default_branch
    }

    /// 返回跨平台安全的 `file://` 远端 URL
    pub fn file_url(&self) -> String {
        path_to_file_url(&self.bare_dir)
    }

    /// 构造针对当前裸仓的隔离 Git 命令
    pub fn git_command(&self, args: &[&str]) -> Command {
        build_isolated_git_command(&self.bare_dir, &self.git_env, args)
    }

    /// 读取裸仓内指定引用（如 `refs/heads/main`）指向的提交 OID
    pub fn ref_oid(&self, rev: &str) -> Option<String> {
        let out = self
            .git_command(&["rev-parse", "--verify", rev])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if oid.is_empty() {
            None
        } else {
            Some(oid)
        }
    }
}

// ============================================================================
// 3. DualCloneFixture：双克隆协作、合并、领先/落后与分叉冲突夹具
// ============================================================================

/// 双克隆夹具工作区侧标识
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneSide {
    CloneA,
    CloneB,
}

/// `setup_ahead_behind` 构造结果摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AheadBehindSetup {
    pub a_commits: Vec<String>,
    pub b_commits: Vec<String>,
    pub ahead: u32,
    pub behind: u32,
}

/// `setup_diverged_conflict` 构造结果摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DivergedConflictSetup {
    pub file_path: String,
    pub base_oid: String,
    pub local_a_oid: String,
    pub remote_b_oid: String,
}

/// 持有真实本地裸远端与两份独立克隆工作区（`clone_a` / `clone_b`）的同步测试夹具
pub struct DualCloneFixture {
    remote: BareRemoteFixture,
    _work_guard: ExclusiveTempDir,
    work_root: PathBuf,
    clone_a: PathBuf,
    clone_b: PathBuf,
    git_env: IsolatedGitEnv,
    commit_step: AtomicU64,
}

impl DualCloneFixture {
    /// 初始化包含公共 `main` 基线提交的裸远端与双克隆工作区
    pub fn new(label: &str) -> Self {
        let remote = BareRemoteFixture::new(label);
        let work_guard = ExclusiveTempDir::new_or_panic(&format!("turret-m11-dual-{label}"));
        let work_root = work_guard.path().to_path_buf();
        let clone_a = work_root.join("clone-a");
        let clone_b = work_root.join("clone-b");
        let git_env = IsolatedGitEnv::create_under(&work_root, b"");

        let remote_url = remote.file_url();
        let clone_a_str = clone_a.to_string_lossy().into_owned();
        let mut clone_a_cmd =
            build_isolated_git_command(&work_root, &git_env, &["clone", &remote_url, &clone_a_str]);
        run_git_ok(&mut clone_a_cmd, "clone clone-a from bare remote");

        configure_local_worktree_isolation(
            &clone_a,
            "Turret Clone A",
            "clone-a@turret.local",
            &git_env,
        );

        let mut checkout_main =
            build_isolated_git_command(&clone_a, &git_env, &["checkout", "-B", "main"]);
        run_git_ok(&mut checkout_main, "checkout -B main in clone-a");

        write_worktree_file(&clone_a, "README.md", b"# DualCloneFixture Baseline\n");
        write_worktree_file(&clone_a, "shared.txt", b"line 1\nshared baseline\nline 3\n");

        let mut add_cmd = build_isolated_git_command(&clone_a, &git_env, &["add", "-A"]);
        run_git_ok(&mut add_cmd, "stage baseline files in clone-a");

        let init_ts = format!("{M11_BASE_COMMIT_TIMESTAMP} +0000");
        let mut init_commit = build_isolated_git_command(
            &clone_a,
            &git_env,
            &["commit", "-m", "chore: dual clone baseline"],
        );
        init_commit
            .env("GIT_AUTHOR_DATE", &init_ts)
            .env("GIT_COMMITTER_DATE", &init_ts);
        run_git_ok(&mut init_commit, "initial baseline commit in clone-a");

        let mut push_init =
            build_isolated_git_command(&clone_a, &git_env, &["push", "-u", "origin", "main"]);
        run_git_ok(&mut push_init, "push baseline main from clone-a");

        let clone_b_str = clone_b.to_string_lossy().into_owned();
        let mut clone_b_cmd =
            build_isolated_git_command(&work_root, &git_env, &["clone", &remote_url, &clone_b_str]);
        run_git_ok(&mut clone_b_cmd, "clone clone-b from bare remote");

        configure_local_worktree_isolation(
            &clone_b,
            "Turret Clone B",
            "clone-b@turret.local",
            &git_env,
        );

        Self {
            remote,
            _work_guard: work_guard,
            work_root,
            clone_a,
            clone_b,
            git_env,
            commit_step: AtomicU64::new(1),
        }
    }

    /// 返回内部裸远端夹具引用
    pub fn remote(&self) -> &BareRemoteFixture {
        &self.remote
    }

    /// 返回工作区隔离根目录路径
    pub fn work_root(&self) -> &Path {
        &self.work_root
    }

    /// 返回隔离 `HOME` 子目录路径
    pub fn isolated_home_dir(&self) -> &Path {
        &self.git_env.home_dir
    }

    /// 返回隔离 `XDG_CONFIG_HOME` 子目录路径
    pub fn isolated_xdg_config_home(&self) -> &Path {
        &self.git_env.xdg_config_home
    }

    /// 返回 `clone_a` 工作区路径
    pub fn clone_a_path(&self) -> &Path {
        &self.clone_a
    }

    /// 返回 `clone_b` 工作区路径
    pub fn clone_b_path(&self) -> &Path {
        &self.clone_b
    }

    /// 按侧标识返回对应克隆工作区路径
    pub fn path_for(&self, side: CloneSide) -> &Path {
        match side {
            CloneSide::CloneA => &self.clone_a,
            CloneSide::CloneB => &self.clone_b,
        }
    }

    /// 构造在指定克隆工作区执行的隔离 Git 命令
    pub fn git_command(&self, side: CloneSide, args: &[&str]) -> Command {
        build_isolated_git_command(self.path_for(side), &self.git_env, args)
    }

    fn next_deterministic_timestamp(&self) -> i64 {
        let step = self.commit_step.fetch_add(1, Ordering::Relaxed) as i64;
        M11_BASE_COMMIT_TIMESTAMP + step * 60
    }

    /// 在 `clone_a` 写入指定文件并创建确定性提交，返回新提交 OID
    pub fn commit_in_a(&self, rel_path: &str, content: &[u8], message: &str) -> String {
        let ts = self.next_deterministic_timestamp();
        self.commit_with_timestamp(CloneSide::CloneA, rel_path, content, message, ts)
    }

    /// 在 `clone_b` 写入指定文件并创建确定性提交，返回新提交 OID
    pub fn commit_in_b(&self, rel_path: &str, content: &[u8], message: &str) -> String {
        let ts = self.next_deterministic_timestamp();
        self.commit_with_timestamp(CloneSide::CloneB, rel_path, content, message, ts)
    }

    /// 使用显式 Unix 秒级时间戳在指定克隆侧创建提交（便于构造同时间戳提交验证排序稳定性）
    pub fn commit_with_timestamp(
        &self,
        side: CloneSide,
        rel_path: &str,
        content: &[u8],
        message: &str,
        timestamp_sec: i64,
    ) -> String {
        let repo_dir = self.path_for(side);
        write_worktree_file(repo_dir, rel_path, content);

        let mut add_cmd = self.git_command(side, &["add", "--", rel_path]);
        run_git_ok(&mut add_cmd, &format!("stage {rel_path}"));

        let date_str = format!("{timestamp_sec} +0000");
        let mut commit_cmd = self.git_command(side, &["commit", "-m", message]);
        commit_cmd
            .env("GIT_AUTHOR_DATE", &date_str)
            .env("GIT_COMMITTER_DATE", &date_str);
        run_git_ok(&mut commit_cmd, &format!("commit '{message}'"));

        self.head_oid(side)
    }

    /// 在 `clone_a` 构造包含双 parent 的真实非快进合并提交，返回 `(merge_oid, parent_oids)`
    pub fn create_merge_commit_in_a(
        &self,
        branch_name: &str,
        branch_file: &str,
        branch_content: &[u8],
        main_file: &str,
        main_content: &[u8],
        merge_message: &str,
    ) -> (String, Vec<String>) {
        let mut checkout_branch =
            self.git_command(CloneSide::CloneA, &["checkout", "-b", branch_name]);
        run_git_ok(&mut checkout_branch, "checkout feature branch in clone-a");
        let _branch_oid = self.commit_in_a(
            branch_file,
            branch_content,
            &format!("feat({branch_name}): branch side commit"),
        );

        let mut checkout_main = self.git_command(CloneSide::CloneA, &["checkout", "main"]);
        run_git_ok(&mut checkout_main, "checkout main before merge in clone-a");
        let _main_oid =
            self.commit_in_a(main_file, main_content, "feat(main): parallel main commit");

        let merge_ts = format!("{} +0000", self.next_deterministic_timestamp());
        let mut merge_cmd = self.git_command(
            CloneSide::CloneA,
            &["merge", "--no-ff", branch_name, "-m", merge_message],
        );
        merge_cmd
            .env("GIT_AUTHOR_DATE", &merge_ts)
            .env("GIT_COMMITTER_DATE", &merge_ts);
        run_git_ok(&mut merge_cmd, "create merge commit in clone-a");

        let merge_oid = self.head_oid(CloneSide::CloneA);
        let parents = self.commit_parents(CloneSide::CloneA, "HEAD");
        assert_eq!(
            parents.len(),
            2,
            "expected merge commit to have strictly 2 parents, got {parents:?}"
        );
        (merge_oid, parents)
    }

    /// 将 `clone_a` 当前 `main` 推送至远端（非快进等拒绝返回 `Err(Output)`）
    pub fn push_a(&self) -> Result<Output, Output> {
        let out = self
            .git_command(CloneSide::CloneA, &["push", "origin", "main"])
            .output()
            .expect("spawn git push in clone-a");
        if out.status.success() {
            Ok(out)
        } else {
            Err(out)
        }
    }

    /// 使用 `--porcelain` 将 `clone_a` 当前 `main` 推送至远端（便于机器可读断言非快进拒绝原因）
    pub fn push_a_porcelain(&self) -> Result<Output, Output> {
        let out = self
            .git_command(
                CloneSide::CloneA,
                &["push", "--porcelain", "origin", "main"],
            )
            .output()
            .expect("spawn git push --porcelain in clone-a");
        if out.status.success() {
            Ok(out)
        } else {
            Err(out)
        }
    }

    /// 将 `clone_b` 当前 `main` 推送至远端（非快进等拒绝返回 `Err(Output)`）
    pub fn push_b(&self) -> Result<Output, Output> {
        let out = self
            .git_command(CloneSide::CloneB, &["push", "origin", "main"])
            .output()
            .expect("spawn git push in clone-b");
        if out.status.success() {
            Ok(out)
        } else {
            Err(out)
        }
    }

    /// 在 `clone_a` 执行 `git fetch origin --prune`
    pub fn fetch_a(&self) -> Output {
        let mut cmd = self.git_command(CloneSide::CloneA, &["fetch", "origin", "--prune"]);
        run_git_ok(&mut cmd, "fetch origin in clone-a")
    }

    /// 在 `clone_b` 执行 `git fetch origin --prune`
    pub fn fetch_b(&self) -> Output {
        let mut cmd = self.git_command(CloneSide::CloneB, &["fetch", "origin", "--prune"]);
        run_git_ok(&mut cmd, "fetch origin in clone-b")
    }

    /// 在 `clone_a` 执行合并模式拉取（遇到冲突返回 `Err(Output)`）
    pub fn pull_a_merge(&self) -> Result<Output, Output> {
        let ts = format!("{} +0000", self.next_deterministic_timestamp());
        let mut cmd = self.git_command(
            CloneSide::CloneA,
            &["pull", "--no-rebase", "--no-edit", "origin", "main"],
        );
        cmd.env("GIT_AUTHOR_DATE", &ts)
            .env("GIT_COMMITTER_DATE", &ts);
        let out = cmd.output().expect("spawn git pull in clone-a");
        if out.status.success() {
            Ok(out)
        } else {
            Err(out)
        }
    }

    /// 构造 `clone_a` 相对 `origin/main` 精确领先 `a_ahead_count`、落后 `b_ahead_count` 的分叉状态
    pub fn setup_ahead_behind(
        &self,
        a_ahead_count: usize,
        b_ahead_count: usize,
    ) -> AheadBehindSetup {
        let mut b_commits = Vec::with_capacity(b_ahead_count);
        for idx in 1..=b_ahead_count {
            let file = format!("remote_b_{idx}.txt");
            let body = format!("remote commit #{idx}\n");
            let oid = self.commit_in_b(&file, body.as_bytes(), &format!("feat(b): remote #{idx}"));
            b_commits.push(oid);
        }
        if b_ahead_count > 0 {
            self.push_b()
                .expect("push_b must succeed during setup_ahead_behind");
        }

        let mut a_commits = Vec::with_capacity(a_ahead_count);
        for idx in 1..=a_ahead_count {
            let file = format!("local_a_{idx}.txt");
            let body = format!("local commit #{idx}\n");
            let oid = self.commit_in_a(&file, body.as_bytes(), &format!("feat(a): local #{idx}"));
            a_commits.push(oid);
        }

        self.fetch_a();
        let (ahead, behind) = self.rev_list_ahead_behind(CloneSide::CloneA, "HEAD", "origin/main");

        AheadBehindSetup {
            a_commits,
            b_commits,
            ahead,
            behind,
        }
    }

    /// 构造双端对同一文件同位置修改导致的真实分叉冲突场景（`push_a` 非快进拒收且 `pull_a_merge` 冲突）
    pub fn setup_diverged_conflict(&self, rel_path: &str) -> DivergedConflictSetup {
        let base_oid = self.commit_in_a(
            rel_path,
            b"header\nshared conflict line\nfooter\n",
            "chore: seed conflict baseline",
        );
        self.push_a()
            .expect("push conflict baseline from clone-a must succeed");

        self.fetch_b();
        let mut reset_b = self.git_command(CloneSide::CloneB, &["reset", "--hard", "origin/main"]);
        run_git_ok(&mut reset_b, "sync clone-b to conflict baseline");

        let remote_b_oid = self.commit_in_b(
            rel_path,
            b"header\nremote clone-b conflicting line\nfooter\n",
            "fix(b): modify shared line on remote",
        );
        self.push_b()
            .expect("push clone-b conflicting change must succeed");

        let local_a_oid = self.commit_in_a(
            rel_path,
            b"header\nlocal clone-a conflicting line\nfooter\n",
            "fix(a): modify shared line locally",
        );
        self.fetch_a();

        DivergedConflictSetup {
            file_path: rel_path.to_string(),
            base_oid,
            local_a_oid,
            remote_b_oid,
        }
    }

    /// 读取指定克隆工作区当前的 `HEAD` 提交 OID
    pub fn head_oid(&self, side: CloneSide) -> String {
        let mut cmd = self.git_command(side, &["rev-parse", "HEAD"]);
        let out = run_git_ok(&mut cmd, "rev-parse HEAD");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// 读取指定提交的全部父提交 OID 列表
    pub fn commit_parents(&self, side: CloneSide, rev: &str) -> Vec<String> {
        let mut cmd = self.git_command(side, &["rev-list", "--parents", "-n", "1", rev]);
        let out = run_git_ok(&mut cmd, "rev-list --parents");
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = text.split_ascii_whitespace();
        let _self_oid = parts.next();
        parts.map(ToString::to_string).collect()
    }

    /// 读取两个引用之间的 `(ahead, behind)` 提交数差值
    pub fn rev_list_ahead_behind(
        &self,
        side: CloneSide,
        left_ref: &str,
        right_ref: &str,
    ) -> (u32, u32) {
        let range = format!("{left_ref}...{right_ref}");
        let mut cmd = self.git_command(side, &["rev-list", "--left-right", "--count", &range]);
        let out = run_git_ok(&mut cmd, "rev-list --left-right --count");
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = text.split_ascii_whitespace();
        let ahead = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .expect("parse ahead count from rev-list");
        let behind = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .expect("parse behind count from rev-list");
        (ahead, behind)
    }
}

// ============================================================================
// 4. SlowTransportFixture：真实限速 Git Clone、整树取消与目录保护夹具
// ============================================================================

/// 暂存目录归属标记（防止跨操作误删或符号链接偷换）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StagingOwnerMarker {
    operation_id: String,
    target_name: String,
    canonical_staging_dir: String,
}

/// `slow_upload_pack.py` 启动真实 `git upload-pack` 后原子写入的启动标记
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadPackStartedMarker {
    wrapper_pid: u32,
    upload_pack_pid: u32,
}

/// `progress_tee.py` 启动真实 `git clone` 后原子写入的进程标记
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClonePidMarker {
    tee_pid: u32,
    git_clone_pid: u32,
}

/// 真实限速 `git clone --progress --upload-pack` 探针配置选项
#[derive(Debug, Clone)]
pub struct RealGitCloneProbeOptions {
    pub target_name: String,
    pub operation_id: String,
    pub chunk_size: usize,
    pub delay_per_chunk: Duration,
    pub cancel_after_progress_observed: bool,
    pub timeout: Duration,
}

/// 真实限速 `git clone` 探针执行结果（记录整树取消、无残留进程与目录清理终态）
#[derive(Debug, Clone)]
pub struct RealGitCloneProbeResult {
    pub operation_id: String,
    pub terminal_kinds: Vec<CloneTerminalKind>,
    pub terminal_kind: CloneTerminalKind,
    pub cleanup_status: CloneCleanupStatus,
    pub retained_temp_path: Option<String>,
    pub started_marker_observed: bool,
    pub progress_observed_before_cancel: bool,
    pub wrapper_pid: Option<u32>,
    pub upload_pack_pid: Option<u32>,
    pub tee_pid: Option<u32>,
    pub git_clone_pid: Option<u32>,
    pub any_process_still_alive: bool,
    pub parsed_progress_frames: Vec<ParsedCloneProgress>,
    pub elapsed: Duration,
    pub target_dir: PathBuf,
    pub staging_dir: PathBuf,
    pub git_stderr: String,
}

/// 控制目录清理守卫（仅回收夹具脚本控制目录，绝不触碰目标目录或暂存目录）
struct ControlDirGuard {
    path: PathBuf,
}

impl Drop for ControlDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 校验目标目录名必须仅为单个 `Component::Normal`（拒绝 `..`、`/`、`\`、绝对路径、盘符、多段路径与控制字符）
pub fn validate_single_normal_target_name(target_name: &str) -> Result<&str, String> {
    if target_name.is_empty() || target_name.trim() != target_name {
        return Err("target_name must be non-empty without leading or trailing whitespace".into());
    }
    if target_name.chars().any(char::is_control) {
        return Err("target_name must not contain control characters".into());
    }
    if target_name.contains('/') || target_name.contains('\\') || target_name.contains(':') {
        return Err(format!(
            "target_name must be a single path segment without '/', '\\' or ':': '{target_name}'"
        ));
    }
    if target_name == "." || target_name == ".." {
        return Err(format!(
            "target_name must not be '.' or '..': '{target_name}'"
        ));
    }

    let mut comps = Path::new(target_name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(seg)), None) if seg == OsStr::new(target_name) => Ok(target_name),
        _ => Err(format!(
            "target_name must resolve to exactly one Component::Normal: '{target_name}'"
        )),
    }
}

/// 对 POSIX shell（含 Git for Windows 内置 `sh`）安全单引号转义
fn sh_single_quote(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err("shell token must be non-empty without NUL or newline".into());
    }
    let escaped = raw.replace('\'', "'\"'\"'");
    Ok(format!("'{escaped}'"))
}

/// 解析本机可用的 Python 3 解释器路径（零平台条件编译分支）
fn resolve_python3_program(env_state: &EnvFixState) -> Result<PathBuf, String> {
    let candidates: &[&str] = match current_platform() {
        PlatformTarget::Windows => &["python3.exe", "python.exe", "python3", "python"],
        PlatformTarget::MacOs | PlatformTarget::Linux => &["python3", "python"],
    };

    let check_python3 = |program: &Path| -> bool {
        let Ok(out) = Command::new(program).arg("--version").output() else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        stdout.contains("Python 3.") || stderr.contains("Python 3.")
    };

    let merged_path = env_state.merged_path_env();
    for dir in std::env::split_paths(&merged_path) {
        for name in candidates {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) && check_python3(&candidate) {
                return Ok(candidate);
            }
        }
    }

    for name in candidates {
        let path = PathBuf::from(name);
        if check_python3(&path) {
            return Ok(path);
        }
    }

    Err("unable to locate a working python3 executable for SlowTransportFixture".into())
}

/// 生成限速包装脚本 `slow_upload_pack.py`（写入 `started.marker`、双向非阻塞分块转发并在管道关闭时回收子进程）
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

cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "upload_pack_config.json")
with open(cfg_path, "r", encoding="utf-8") as cfg_file:
    cfg = json.load(cfg_file)

git_bin = cfg["gitBin"]
marker_path = cfg["startedMarkerPath"]
chunk_size = max(1, int(cfg["chunkSize"]))
delay_sec = max(0.0, float(cfg["delayMs"]) / 1000.0)

proc = subprocess.Popen(
    [git_bin, "upload-pack", *sys.argv[1:]],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
)

stop_event = threading.Event()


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

# 启动真实 git upload-pack 后立即原子写入 started.marker
marker_tmp = marker_path + ".tmp"
with open(marker_tmp, "w", encoding="utf-8") as marker_file:
    json.dump({"wrapperPid": os.getpid(), "uploadPackPid": proc.pid}, marker_file)
    marker_file.flush()
    os.fsync(marker_file.fileno())
os.replace(marker_tmp, marker_path)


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


stdin_thread = threading.Thread(target=forward_stdin, daemon=True)
stdin_thread.start()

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
        if delay_sec > 0.0:
            if stop_event.wait(delay_sec):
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
        if exit_code == 0:
            try:
                proc.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                cleanup_child()
        else:
            cleanup_child()
    if exit_code == 0:
        rc = proc.poll()
        exit_code = rc if rc is not None else 1

sys.exit(exit_code)
"#;

/// 生成实时 stderr 镜像脚本 `progress_tee.py`（供 `ProcessRunner` 监管真实 `git clone` 进程树并实时观测 stderr 进度）
const PROGRESS_TEE_PY: &str = r#"import json
import os
import signal
import subprocess
import sys
import threading

try:
    import msvcrt
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
    msvcrt.setmode(sys.stderr.fileno(), os.O_BINARY)
except (ImportError, AttributeError, OSError):
    pass

cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "tee_config.json")
with open(cfg_path, "r", encoding="utf-8") as cfg_file:
    cfg = json.load(cfg_file)

git_cmd = cfg["gitCmd"]
cwd = cfg["cwd"]
stderr_log_path = cfg["stderrLogPath"]
clone_pid_marker = cfg["clonePidMarkerPath"]

proc = subprocess.Popen(
    git_cmd,
    cwd=cwd,
    stdin=subprocess.DEVNULL,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)

pid_tmp = clone_pid_marker + ".tmp"
with open(pid_tmp, "w", encoding="utf-8") as pid_file:
    json.dump({"teePid": os.getpid(), "gitClonePid": proc.pid}, pid_file)
    pid_file.flush()
    os.fsync(pid_file.fileno())
os.replace(pid_tmp, clone_pid_marker)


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
    cleanup_child()
    os._exit(143)


for sig_name in ("SIGTERM", "SIGINT"):
    sig = getattr(signal, sig_name, None)
    if sig is not None:
        try:
            signal.signal(sig, handle_signal)
        except (OSError, ValueError):
            pass


def drain_stdout():
    try:
        fd = proc.stdout.fileno()
        out_fd = sys.stdout.fileno()
        while True:
            chunk = os.read(fd, 4096)
            if not chunk:
                break
            try:
                os.write(out_fd, chunk)
            except OSError:
                break
    except OSError:
        pass
    finally:
        try:
            proc.stdout.close()
        except OSError:
            pass


stdout_thread = threading.Thread(target=drain_stdout, daemon=True)
stdout_thread.start()

try:
    err_fd = proc.stderr.fileno()
    my_err_fd = sys.stderr.fileno()
    with open(stderr_log_path, "ab") as log_file:
        while True:
            chunk = os.read(err_fd, 4096)
            if not chunk:
                break
            log_file.write(chunk)
            log_file.flush()
            try:
                os.write(my_err_fd, chunk)
            except OSError:
                pass
except OSError:
    pass
finally:
    try:
        proc.stderr.close()
    except OSError:
        pass

rc = proc.wait()
stdout_thread.join(timeout=1.0)
sys.exit(rc if rc is not None else 1)
"#;

/// 递归检查目录树中是否存在符号链接（全程仅用 `symlink_metadata`，绝不跟随符号链接）
fn tree_contains_no_symlinks(dir: &Path) -> Result<bool, String> {
    let entries = fs::read_dir(dir)
        .map_err(|err| format!("failed reading directory '{}': {err}", dir.display()))?;
    for entry_res in entries {
        let entry = entry_res
            .map_err(|err| format!("failed reading entry in '{}': {err}", dir.display()))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|err| format!("failed stat '{}': {err}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Ok(false);
        }
        if meta.is_dir() && !tree_contains_no_symlinks(&path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 慢速/可取消克隆传输夹具：内置真实多提交本地裸远端、目录保护校验与真实 `upload-pack` 限速整树取消探针
pub struct SlowTransportFixture {
    remote: BareRemoteFixture,
    _work_guard: ExclusiveTempDir,
    work_root: PathBuf,
    git_env: IsolatedGitEnv,
    remote_head_oid: String,
    known_blob_names: HashSet<String>,
}

impl SlowTransportFixture {
    /// 构建包含多提交不可压缩载荷的真实本地裸远端与目录隔离环境
    pub fn new(label: &str) -> Self {
        let remote = BareRemoteFixture::new(&format!("slow-{label}"));
        let work_guard = ExclusiveTempDir::new_or_panic(&format!("turret-m11-slow-{label}"));
        let work_root = work_guard.path().to_path_buf();
        let seed_dir = work_root.join("seed-repo");
        let git_env = IsolatedGitEnv::create_under(&work_root, b"");

        fs::create_dir_all(&seed_dir).expect("create slow transport seed dir");

        init_git_repo_with_branch(&seed_dir, false, "main", &git_env);
        configure_local_worktree_isolation(
            &seed_dir,
            "Turret Slow Seed",
            "slow-seed@turret.local",
            &git_env,
        );

        // 使用确定性伪随机字节构造不可压缩对象提交（总计 ~256 KiB），保证真实 upload-pack 传输可分块限速
        let mut rng_state: u64 = 0x5455_5252_4554_1101;
        let mut next_u64 = || {
            rng_state = rng_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = rng_state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };

        let mut known_blob_names = HashSet::with_capacity(SLOW_FIXTURE_BLOB_COUNT);
        for idx in 1..=SLOW_FIXTURE_BLOB_COUNT {
            let mut payload = Vec::with_capacity(32 * 1024);
            while payload.len() < 32 * 1024 {
                payload.extend_from_slice(&next_u64().to_le_bytes());
            }
            let blob_name = format!("chunk_{idx:02}.bin");
            let file_name = format!("blobs/{blob_name}");
            known_blob_names.insert(blob_name);
            write_worktree_file(&seed_dir, &file_name, &payload);

            let mut add_cmd =
                build_isolated_git_command(&seed_dir, &git_env, &["add", "--", &file_name]);
            run_git_ok(&mut add_cmd, "stage slow fixture blob");

            let ts = format!("{} +0000", M11_BASE_COMMIT_TIMESTAMP + (idx as i64) * 60);
            let msg = format!("chore(fixture): add slow payload #{idx}");
            let mut commit_cmd =
                build_isolated_git_command(&seed_dir, &git_env, &["commit", "-m", &msg]);
            commit_cmd
                .env("GIT_AUTHOR_DATE", &ts)
                .env("GIT_COMMITTER_DATE", &ts);
            run_git_ok(&mut commit_cmd, "commit slow fixture blob");
        }

        let remote_url = remote.file_url();
        let mut add_remote = build_isolated_git_command(
            &seed_dir,
            &git_env,
            &["remote", "add", "origin", &remote_url],
        );
        run_git_ok(&mut add_remote, "add origin in slow seed repo");

        let mut push_cmd =
            build_isolated_git_command(&seed_dir, &git_env, &["push", "-u", "origin", "main"]);
        run_git_ok(&mut push_cmd, "push slow seed repo to bare remote");

        let remote_head_oid = remote
            .ref_oid("refs/heads/main")
            .expect("bare remote main OID must exist");

        Self {
            remote,
            _work_guard: work_guard,
            work_root,
            git_env,
            remote_head_oid,
            known_blob_names,
        }
    }

    /// 返回内部真实本地裸远端引用
    pub fn remote(&self) -> &BareRemoteFixture {
        &self.remote
    }

    /// 返回隔离工作根目录路径
    pub fn work_root(&self) -> &Path {
        &self.work_root
    }

    /// 返回本地裸远端的 `file://` URL
    pub fn remote_url(&self) -> String {
        self.remote.file_url()
    }

    /// 返回裸远端 `main` 分支最新 OID
    pub fn remote_head_oid(&self) -> &str {
        &self.remote_head_oid
    }

    /// 返回确定性 `git clone --progress` 分片回放样本（覆盖 `\r` 覆盖、跨块分片与全阶段切换）
    pub fn progress_replay_chunks_with_cr_and_splits() -> Vec<&'static str> {
        vec![
            "Cloning into 'turret-demo'...\nremote: Enumerating objects: 120, done.\r",
            "remote: Counting objects:  25% (30/120)\rremote: Counting objects: 100% (120/120), done.\n",
            "remote: Compressing objects:  50% (40/80)\rremote: Compressing obj",
            "ects: 100% (80/80), done.\nReceiving objects:  4",
            "2% (50/120), 1.25 MiB | 512.00 KiB/s\rReceiving objects: 100% (120/120), 2.80 MiB | 1.10 MiB/s, done.\n",
            "Resolving deltas:  75% (30/40)\rResolving deltas: 100% (40/40), done.\n",
            "Checking out files:  60% (6/10)\rUpdating files: 100% (10/10), done.\n",
        ]
    }

    /// 返回无百分比未知总量流样本（所有解析条目均必须保持 `percent == None`）
    pub fn unknown_total_progress_samples() -> Vec<&'static str> {
        vec![
            "remote: Enumerating objects: 48\r",
            "remote: Counting objects: 19\r",
            "Receiving objects: 32\r",
            "Resolving deltas: 14\r",
            "Checking out files: 7\r",
        ]
    }

    /// 校验目标路径并独占创建带 `operation_id` 归属标记的独立临时暂存目录
    ///
    /// 严格红线：
    /// 1. 仅允许单个 `Component::Normal` 的 `target_name`；
    /// 2. 若 `target_dir` 已存在（含文件、目录或符号链接），立即返回 `Err`，绝不执行 `remove_dir_all(&target_dir)`。
    pub fn allocate_owned_staging_dir(
        &self,
        target_name: &str,
        operation_id: &str,
    ) -> Result<(PathBuf, PathBuf), String> {
        let safe_name = validate_single_normal_target_name(target_name)?;
        let op_id = operation_id.trim();
        if op_id.is_empty()
            || op_id.chars().any(char::is_control)
            || op_id.contains('/')
            || op_id.contains('\\')
        {
            return Err(
                "operation_id must be non-empty without control characters or path separators"
                    .into(),
            );
        }

        let canonical_work_root = fs::canonicalize(&self.work_root)
            .map(|p| strip_windows_verbatim_prefix(&p))
            .map_err(|err| format!("failed to canonicalize work_root: {err}"))?;

        let target_dir = self.work_root.join(safe_name);
        match fs::symlink_metadata(&target_dir) {
            Ok(_) => {
                return Err(format!(
                    "refusing to clone into already existing target path '{}'",
                    target_dir.display()
                ));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "failed to inspect target path '{}': {err}",
                    target_dir.display()
                ));
            }
        }

        let parent_canonical = target_dir
            .parent()
            .ok_or_else(|| "target_dir missing parent".to_string())
            .and_then(|p| {
                fs::canonicalize(p)
                    .map(|c| strip_windows_verbatim_prefix(&c))
                    .map_err(|err| format!("failed to canonicalize target parent: {err}"))
            })?;
        if parent_canonical != canonical_work_root {
            return Err("target_dir parent escaped fixture work_root boundary".into());
        }

        // 使用 create_dir 独占创建独立暂存目录，绝不复用或删除既有目录
        let pid = std::process::id();
        let staging_dir = loop {
            let seq = NEXT_STAGING_NONCE.fetch_add(1, Ordering::SeqCst);
            let candidate = self
                .work_root
                .join(format!(".staging-{safe_name}-{pid}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(format!(
                        "failed to exclusively create staging dir '{}': {err}",
                        candidate.display()
                    ));
                }
            }
        };

        let canonical_staging = fs::canonicalize(&staging_dir)
            .map(|p| strip_windows_verbatim_prefix(&p))
            .map_err(|err| format!("failed to canonicalize staging dir: {err}"))?;
        if canonical_staging == canonical_work_root
            || !canonical_staging.starts_with(&canonical_work_root)
        {
            return Err("created staging dir escaped fixture work_root boundary".into());
        }

        let owner_marker = StagingOwnerMarker {
            operation_id: op_id.to_string(),
            target_name: safe_name.to_string(),
            canonical_staging_dir: path_to_git_string(&canonical_staging),
        };
        let marker_bytes = serde_json::to_vec_pretty(&owner_marker)
            .map_err(|err| format!("failed serializing staging owner marker: {err}"))?;
        fs::write(staging_dir.join(SLOW_CLONE_OWNER_MARKER_FILE), marker_bytes)
            .map_err(|err| format!("failed writing staging owner marker: {err}"))?;

        Ok((target_dir, staging_dir))
    }

    /// 校验暂存目录路径边界、归属标记与外来变动文件；若存在归属存疑或外来文件则保留目录并返回 `RetainedUncertain`
    pub fn cleanup_owned_staging_dir(
        &self,
        staging_dir: &Path,
        expected_operation_id: &str,
    ) -> (CloneCleanupStatus, Option<String>) {
        let retained_path_str = || Some(path_to_git_string(staging_dir));

        let meta = match fs::symlink_metadata(staging_dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return (CloneCleanupStatus::NotNeeded, None);
            }
            Err(_) => {
                return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
            }
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        }

        let Ok(canonical_work_root) =
            fs::canonicalize(&self.work_root).map(|p| strip_windows_verbatim_prefix(&p))
        else {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        };
        let Ok(canonical_staging) =
            fs::canonicalize(staging_dir).map(|p| strip_windows_verbatim_prefix(&p))
        else {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        };
        if canonical_staging == canonical_work_root
            || !canonical_staging.starts_with(&canonical_work_root)
        {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        }

        // 1. 核验归属标记文件（非符号链接、可读、operation_id 与规范暂存路径完全一致）
        let marker_path = staging_dir.join(SLOW_CLONE_OWNER_MARKER_FILE);
        let Ok(marker_meta) = fs::symlink_metadata(&marker_path) else {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        };
        if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        }
        let Ok(marker_bytes) = fs::read(&marker_path) else {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        };
        let Ok(marker) = serde_json::from_slice::<StagingOwnerMarker>(&marker_bytes) else {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        };
        if marker.operation_id != expected_operation_id.trim()
            || marker.canonical_staging_dir != path_to_git_string(&canonical_staging)
        {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        }

        // 2. 审计暂存目录内是否存在符号链接或外来变动文件
        if !self.is_staging_dir_clean_of_foreign_entries(staging_dir) {
            return (CloneCleanupStatus::RetainedUncertain, retained_path_str());
        }

        // 3. 所有安全边界通过后执行回收
        match fs::remove_dir_all(staging_dir) {
            Ok(()) if fs::symlink_metadata(staging_dir).is_err() => {
                (CloneCleanupStatus::Cleaned, None)
            }
            _ => (CloneCleanupStatus::CleanupFailed, retained_path_str()),
        }
    }

    fn is_staging_dir_clean_of_foreign_entries(&self, staging_dir: &Path) -> bool {
        let Ok(top_entries) = fs::read_dir(staging_dir) else {
            return false;
        };

        for entry_res in top_entries {
            let Ok(entry) = entry_res else {
                return false;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return false;
            };
            if meta.file_type().is_symlink() {
                return false;
            }
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                return false;
            };
            if name == SLOW_CLONE_OWNER_MARKER_FILE {
                if !meta.is_file() {
                    return false;
                }
                continue;
            }
            if name == "repo" {
                if !meta.is_dir() || !self.is_cloned_repo_dir_clean_of_foreign_entries(&path) {
                    return false;
                }
                continue;
            }
            // 暂存目录顶层出现任何未登记的外来文件或目录
            return false;
        }
        true
    }

    fn is_cloned_repo_dir_clean_of_foreign_entries(&self, repo_dir: &Path) -> bool {
        let Ok(entries) = fs::read_dir(repo_dir) else {
            return false;
        };

        for entry_res in entries {
            let Ok(entry) = entry_res else {
                return false;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return false;
            };
            if meta.file_type().is_symlink() {
                return false;
            }
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                return false;
            };
            if name == ".git" {
                if !meta.is_dir() || !tree_contains_no_symlinks(&path).unwrap_or(false) {
                    return false;
                }
                continue;
            }
            if name == "blobs" {
                if !meta.is_dir() {
                    return false;
                }
                let Ok(blob_entries) = fs::read_dir(&path) else {
                    return false;
                };
                for blob_res in blob_entries {
                    let Ok(blob_entry) = blob_res else {
                        return false;
                    };
                    let blob_path = blob_entry.path();
                    let Ok(blob_meta) = fs::symlink_metadata(&blob_path) else {
                        return false;
                    };
                    if blob_meta.file_type().is_symlink() || !blob_meta.is_file() {
                        return false;
                    }
                    let blob_file_name = blob_entry.file_name();
                    let Some(blob_name) = blob_file_name.to_str() else {
                        return false;
                    };
                    if !self.known_blob_names.contains(blob_name) {
                        return false;
                    }
                }
                continue;
            }
            // 克隆工作树内出现任何外来文件或目录
            return false;
        }
        true
    }

    /// 交付暂存目录中的克隆仓库至 `target_dir`（再次检查禁止覆盖已有目标，绝不删除 `target_dir`）
    fn deliver_owned_staging_repo(
        &self,
        staging_dir: &Path,
        target_dir: &Path,
        expected_operation_id: &str,
    ) -> Result<(), String> {
        match fs::symlink_metadata(target_dir) {
            Ok(_) => {
                return Err(format!(
                    "refusing to overwrite existing target directory during delivery: '{}'",
                    target_dir.display()
                ));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "failed inspecting target directory before delivery '{}': {err}",
                    target_dir.display()
                ));
            }
        }

        let clone_work = staging_dir.join("repo");
        if !clone_work.is_dir() {
            return Err(format!(
                "cloned repo work directory missing at '{}'",
                clone_work.display()
            ));
        }

        fs::rename(&clone_work, target_dir).map_err(|err| {
            format!(
                "failed delivering cloned repo from '{}' to '{}': {err}",
                clone_work.display(),
                target_dir.display()
            )
        })?;

        let (cleanup_status, _) =
            self.cleanup_owned_staging_dir(staging_dir, expected_operation_id);
        if !matches!(
            cleanup_status,
            CloneCleanupStatus::Cleaned | CloneCleanupStatus::NotNeeded
        ) {
            return Err(format!(
                "failed cleaning staging wrapper dir after delivery: status={cleanup_status:?}"
            ));
        }
        Ok(())
    }

    /// 通过 `python3 slow_upload_pack.py` + `git clone --progress --upload-pack` + `ProcessRunner` 执行真实慢速克隆与整树取消探针
    pub async fn run_real_git_clone_probe(
        &self,
        options: RealGitCloneProbeOptions,
    ) -> Result<RealGitCloneProbeResult, String> {
        self.run_real_git_clone_probe_with_hooks(options, None::<fn(&Path)>, None::<fn(&Path)>)
            .await
    }

    /// 执行真实慢速克隆与整树取消探针，并允许在交付前或取消清理前注入测试钩子（如并发哨兵目标或外来文件）
    pub async fn run_real_git_clone_probe_with_hooks<FDeliver, FCleanup>(
        &self,
        options: RealGitCloneProbeOptions,
        before_deliver_hook: Option<FDeliver>,
        before_cleanup_hook: Option<FCleanup>,
    ) -> Result<RealGitCloneProbeResult, String>
    where
        FDeliver: FnOnce(&Path),
        FCleanup: FnOnce(&Path),
    {
        let started = Instant::now();
        let (target_dir, staging_dir) =
            self.allocate_owned_staging_dir(&options.target_name, &options.operation_id)?;

        // 控制脚本与 marker 存放在独立控制目录（不混入 staging_dir，避免污染外来文件审计）
        let ctrl_seq = NEXT_STAGING_NONCE.fetch_add(1, Ordering::SeqCst);
        let control_dir = self
            .work_root
            .join(format!(".ctrl-{}-{ctrl_seq}", std::process::id()));
        fs::create_dir(&control_dir).map_err(|err| {
            format!(
                "failed creating control dir '{}': {err}",
                control_dir.display()
            )
        })?;
        let _control_guard = ControlDirGuard {
            path: control_dir.clone(),
        };

        let env_state = EnvFixState::new();
        let python_bin = resolve_python3_program(&env_state)?;
        let git_bin_raw = env_state.resolve_git_program(None);
        let git_bin = strip_windows_verbatim_prefix(Path::new(&git_bin_raw))
            .to_string_lossy()
            .into_owned();

        let upload_pack_script = control_dir.join("slow_upload_pack.py");
        let started_marker_path = control_dir.join("started.marker");
        let upload_pack_cfg_path = control_dir.join("upload_pack_config.json");
        let tee_script = control_dir.join("progress_tee.py");
        let tee_cfg_path = control_dir.join("tee_config.json");
        let stderr_log_path = control_dir.join("clone_stderr.log");
        let clone_pid_marker_path = control_dir.join("clone_pid.marker");

        fs::write(&upload_pack_script, SLOW_UPLOAD_PACK_PY.as_bytes())
            .map_err(|err| format!("failed writing slow_upload_pack.py: {err}"))?;
        fs::write(&tee_script, PROGRESS_TEE_PY.as_bytes())
            .map_err(|err| format!("failed writing progress_tee.py: {err}"))?;

        let upload_pack_cfg = serde_json::json!({
            "gitBin": git_bin.as_str(),
            "startedMarkerPath": strip_windows_verbatim_prefix(&started_marker_path)
                .to_string_lossy()
                .into_owned(),
            "chunkSize": options.chunk_size.max(256),
            "delayMs": options.delay_per_chunk.as_millis() as u64,
        });
        fs::write(
            &upload_pack_cfg_path,
            serde_json::to_vec_pretty(&upload_pack_cfg)
                .map_err(|err| format!("serialize upload_pack_config.json: {err}"))?,
        )
        .map_err(|err| format!("failed writing upload_pack_config.json: {err}"))?;

        let canonical_upload_script =
            fs::canonicalize(&upload_pack_script).unwrap_or_else(|_| upload_pack_script.clone());
        let upload_script_git_path = path_to_git_string(&canonical_upload_script);
        let python_git_path = path_to_git_string(&python_bin);
        let python_token = if python_git_path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            python_git_path
        } else {
            sh_single_quote(&python_git_path)?
        };
        let upload_pack_arg = format!(
            "{python_token} {}",
            sh_single_quote(&upload_script_git_path)?
        );

        let bare_repo_git_path = path_to_git_string(self.remote.path());
        let clone_work_dir = staging_dir.join("repo");
        let clone_work_git_path = path_to_git_string(&clone_work_dir);

        let tee_cfg = serde_json::json!({
            "gitCmd": [
                git_bin.as_str(),
                "clone",
                "--progress",
                "--no-local",
                "--upload-pack",
                upload_pack_arg.as_str(),
                bare_repo_git_path.as_str(),
                clone_work_git_path.as_str(),
            ],
            "cwd": strip_windows_verbatim_prefix(&staging_dir)
                .to_string_lossy()
                .into_owned(),
            "stderrLogPath": strip_windows_verbatim_prefix(&stderr_log_path)
                .to_string_lossy()
                .into_owned(),
            "clonePidMarkerPath": strip_windows_verbatim_prefix(&clone_pid_marker_path)
                .to_string_lossy()
                .into_owned(),
        });
        fs::write(
            &tee_cfg_path,
            serde_json::to_vec_pretty(&tee_cfg)
                .map_err(|err| format!("serialize tee_config.json: {err}"))?,
        )
        .map_err(|err| format!("failed writing tee_config.json: {err}"))?;

        let template_spec = build_git_command_spec(
            current_platform(),
            None,
            &[],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let tee_os_spec = OsCommandSpec {
            program: python_bin.into_os_string(),
            args: vec![OsString::from("-u"), tee_script.into_os_string()],
            cwd: Some(staging_dir.clone()),
            policy: template_spec.policy,
        };
        let mut cmd = build_std_command_os(&tee_os_spec);
        self.git_env.apply_to_command(&mut cmd);
        cmd.env("PATH", env_state.merged_path_env());

        let runner = ProcessRunner::new(env_state);
        let cancel_token = CancellationToken::new();
        let stop_monitor = Arc::new(AtomicBool::new(false));

        let monitor_handle = if options.cancel_after_progress_observed {
            let token_clone = cancel_token.clone();
            let stop_clone = Arc::clone(&stop_monitor);
            let marker_clone = started_marker_path.clone();
            let stderr_clone = stderr_log_path.clone();
            Some(tokio::spawn(async move {
                let wait_started = Instant::now();
                let max_wait = Duration::from_secs(8);
                let mut marker_seen = false;
                let mut progress_seen = false;

                while !stop_clone.load(Ordering::SeqCst) && wait_started.elapsed() < max_wait {
                    if !marker_seen {
                        if let Ok(bytes) = fs::read(&marker_clone) {
                            if serde_json::from_slice::<UploadPackStartedMarker>(&bytes).is_ok() {
                                marker_seen = true;
                            }
                        }
                    }
                    if let Ok(stderr_bytes) = fs::read(&stderr_clone) {
                        if !stderr_bytes.is_empty() {
                            let mut acc = CloneProgressStreamAccumulator::new();
                            let mut parsed = acc.push_bytes(&stderr_bytes);
                            parsed.extend(acc.finish());
                            let has_transfer_phase = parsed.iter().any(|frame| {
                                matches!(
                                    frame.phase,
                                    ClonePhase::Enumerating
                                        | ClonePhase::Counting
                                        | ClonePhase::Compressing
                                        | ClonePhase::Receiving
                                        | ClonePhase::Resolving
                                        | ClonePhase::CheckingOut
                                )
                            });
                            let has_any_progress = !parsed.is_empty();
                            if has_transfer_phase
                                || (marker_seen
                                    && has_any_progress
                                    && wait_started.elapsed() >= Duration::from_millis(1_500))
                            {
                                progress_seen = true;
                            }
                        }
                    }

                    if marker_seen && progress_seen {
                        token_clone.cancel();
                        return (marker_seen, progress_seen);
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }

                if !stop_clone.load(Ordering::SeqCst) {
                    token_clone.cancel();
                }
                (marker_seen, progress_seen)
            }))
        } else {
            None
        };

        let run_res = runner
            .run_command_raw(cmd, Some(&cancel_token), Some(options.timeout))
            .await;
        stop_monitor.store(true, Ordering::SeqCst);

        let (marker_seen_before_cancel, progress_observed_before_cancel) =
            if let Some(handle) = monitor_handle {
                handle.await.unwrap_or((false, false))
            } else {
                (false, false)
            };

        let output = run_res.map_err(|err| {
            let _ = self.cleanup_owned_staging_dir(&staging_dir, &options.operation_id);
            format!(
                "ProcessRunner failed executing real slow git clone: {}",
                err.message
            )
        })?;

        let started_marker = fs::read(&started_marker_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<UploadPackStartedMarker>(&bytes).ok());
        let clone_pid_marker = fs::read(&clone_pid_marker_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ClonePidMarker>(&bytes).ok());

        let wrapper_pid = started_marker.as_ref().map(|m| m.wrapper_pid);
        let upload_pack_pid = started_marker.as_ref().map(|m| m.upload_pack_pid);
        let tee_pid = clone_pid_marker.as_ref().map(|m| m.tee_pid);
        let git_clone_pid = clone_pid_marker.as_ref().map(|m| m.git_clone_pid);
        let started_marker_observed = marker_seen_before_cancel || started_marker.is_some();

        // 核验受管进程树（tee / git clone / slow_upload_pack / git upload-pack）全部已退出无残留
        let tracked_pids: Vec<u32> = [tee_pid, git_clone_pid, wrapper_pid, upload_pack_pid]
            .into_iter()
            .flatten()
            .collect();
        let reap_deadline = Instant::now() + Duration::from_millis(800);
        let mut any_process_still_alive = tracked_pids.iter().any(|&pid| is_process_alive(pid));
        while any_process_still_alive && Instant::now() < reap_deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
            any_process_still_alive = tracked_pids.iter().any(|&pid| is_process_alive(pid));
        }

        let mirror_stderr_bytes = fs::read(&stderr_log_path).unwrap_or_default();
        let best_stderr_bytes = if output.stderr.len() >= mirror_stderr_bytes.len() {
            output.stderr.as_slice()
        } else {
            mirror_stderr_bytes.as_slice()
        };
        let git_stderr = String::from_utf8_lossy(best_stderr_bytes).into_owned();

        let mut progress_acc = CloneProgressStreamAccumulator::new();
        let mut parsed_progress_frames = progress_acc.push_bytes(best_stderr_bytes);
        parsed_progress_frames.extend(progress_acc.finish());

        let mut terminal_kinds = Vec::with_capacity(1);
        let (terminal_kind, cleanup_status, retained_temp_path) = if output.cancelled {
            if let Some(hook) = before_cleanup_hook {
                hook(&staging_dir);
            }
            let (status, retained) =
                self.cleanup_owned_staging_dir(&staging_dir, &options.operation_id);
            terminal_kinds.push(CloneTerminalKind::Cancelled);
            (CloneTerminalKind::Cancelled, status, retained)
        } else if output.success {
            if let Some(hook) = before_deliver_hook {
                hook(&target_dir);
            }
            if let Err(deliver_err) =
                self.deliver_owned_staging_repo(&staging_dir, &target_dir, &options.operation_id)
            {
                let _ = self.cleanup_owned_staging_dir(&staging_dir, &options.operation_id);
                return Err(deliver_err);
            }
            terminal_kinds.push(CloneTerminalKind::Completed);
            (
                CloneTerminalKind::Completed,
                CloneCleanupStatus::NotNeeded,
                None,
            )
        } else {
            if let Some(hook) = before_cleanup_hook {
                hook(&staging_dir);
            }
            let (status, retained) =
                self.cleanup_owned_staging_dir(&staging_dir, &options.operation_id);
            terminal_kinds.push(CloneTerminalKind::Failed);
            (CloneTerminalKind::Failed, status, retained)
        };

        Ok(RealGitCloneProbeResult {
            operation_id: options.operation_id,
            terminal_kinds,
            terminal_kind,
            cleanup_status,
            retained_temp_path,
            started_marker_observed,
            progress_observed_before_cancel,
            wrapper_pid,
            upload_pack_pid,
            tee_pid,
            git_clone_pid,
            any_process_still_alive,
            parsed_progress_frames,
            elapsed: started.elapsed(),
            target_dir,
            staging_dir,
            git_stderr,
        })
    }

    /// 读取克隆完成后目标仓库的 `HEAD` OID（用于校验交付一致性）
    pub fn read_target_head_oid(&self, target_dir: &Path) -> String {
        let mut cmd = build_isolated_git_command(target_dir, &self.git_env, &["rev-parse", "HEAD"]);
        let out = run_git_ok(&mut cmd, "rev-parse HEAD on cloned target");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
}

// ============================================================================
// 5. IsolatedGitConfigFixture：隔离全局 Git 配置与单仓局部身份写入夹具
// ============================================================================

/// 使用隔离 `HOME`、`XDG_CONFIG_HOME`、`GIT_CONFIG_GLOBAL` 与 `GIT_CONFIG_NOSYSTEM=1` 的单仓身份夹具
pub struct IsolatedGitConfigFixture {
    _root_guard: ExclusiveTempDir,
    root_dir: PathBuf,
    git_env: IsolatedGitEnv,
    repo_dir: PathBuf,
}

impl IsolatedGitConfigFixture {
    /// 使用默认预置全局身份配置（`user.name`、`user.email`、`commit.gpgSign`）创建夹具
    pub fn new(label: &str) -> Self {
        Self::with_global_identity(label, "Global Turret User", "global@turret.example", "true")
    }

    /// 使用自定义预置全局身份配置创建夹具
    pub fn with_global_identity(
        label: &str,
        global_user_name: &str,
        global_user_email: &str,
        global_gpg_sign: &str,
    ) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-m11-gitconfig-{label}"));
        let root_dir = root_guard.path().to_path_buf();
        let repo_dir = root_dir.join("repo");

        let global_content = format!(
            "[user]\n\tname = {global_user_name}\n\temail = {global_user_email}\n[commit]\n\tgpgSign = {global_gpg_sign}\n"
        );
        let git_env = IsolatedGitEnv::create_under(&root_dir, global_content.as_bytes());
        fs::create_dir_all(&repo_dir).expect("create isolated config test repo dir");

        init_git_repo_with_branch(&repo_dir, false, "main", &git_env);

        // 仅写入非身份隔离选项，刻意保留本地 user.name / user.email / commit.gpgSign 未设置以验证继承行为
        let mut autocrlf_cmd = build_isolated_git_command(
            &repo_dir,
            &git_env,
            &["config", "--local", "core.autocrlf", "false"],
        );
        run_git_ok(&mut autocrlf_cmd, "set local core.autocrlf");

        Self {
            _root_guard: root_guard,
            root_dir,
            git_env,
            repo_dir,
        }
    }

    /// 返回隔离临时根目录路径
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// 返回隔离测试仓库路径
    pub fn repo_path(&self) -> &Path {
        &self.repo_dir
    }

    /// 返回隔离 `global.gitconfig` 文件路径
    pub fn global_config_path(&self) -> &Path {
        &self.git_env.global_gitconfig
    }

    /// 返回隔离 `HOME` 子目录路径
    pub fn isolated_home_dir(&self) -> &Path {
        &self.git_env.home_dir
    }

    /// 返回隔离 `XDG_CONFIG_HOME` 子目录路径
    pub fn isolated_xdg_config_home(&self) -> &Path {
        &self.git_env.xdg_config_home
    }

    /// 按原始字节读取隔离 `global.gitconfig` 文件内容（用于字节级零变动断言）
    pub fn global_config_bytes(&self) -> Vec<u8> {
        fs::read(&self.git_env.global_gitconfig).expect("read isolated global.gitconfig bytes")
    }

    /// 按 UTF-8 文本读取隔离 `global.gitconfig` 文件内容
    pub fn global_config_text(&self) -> String {
        fs::read_to_string(&self.git_env.global_gitconfig)
            .expect("read isolated global.gitconfig text")
    }

    /// 构造绑定当前隔离 `HOME`、`XDG_CONFIG_HOME`、`GIT_CONFIG_GLOBAL` 与 `GIT_CONFIG_NOSYSTEM=1` 的 Git 命令
    pub fn git_command(&self, args: &[&str]) -> Command {
        build_isolated_git_command(&self.repo_dir, &self.git_env, args)
    }

    fn read_config_value(&self, scope_flag: Option<&str>, key: &str) -> Option<String> {
        let mut args = vec!["config"];
        if let Some(flag) = scope_flag {
            args.push(flag);
        }
        args.push("--get");
        args.push(key);

        let out = self
            .git_command(&args)
            .output()
            .expect("spawn git config --get");
        if !out.status.success() {
            return None;
        }
        let val = String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        Some(val)
    }

    /// 读取隔离全局配置文件中的指定键值
    pub fn read_global_key(&self, key: &str) -> Option<String> {
        self.read_config_value(Some("--global"), key)
    }

    /// 读取当前仓库 `--local` 配置文件中的指定键值
    pub fn read_local_key(&self, key: &str) -> Option<String> {
        self.read_config_value(Some("--local"), key)
    }

    /// 读取当前仓库生效值（`--local` 优先于隔离 `--global`）
    pub fn read_effective_key(&self, key: &str) -> Option<String> {
        self.read_config_value(None, key)
    }

    /// 仅向单仓 `--local` 写入白名单身份键（`user.name` / `user.email` / `commit.gpgSign`）
    pub fn write_local_identity_key(&self, key: &str, value: &str) -> Result<(), String> {
        if !is_allowed_repo_identity_git_key(key) {
            return Err(format!(
                "refused to write non-allowlisted git config key '{key}'"
            ));
        }
        if value.chars().any(char::is_control) {
            return Err(format!(
                "refused to write control characters into git config key '{key}'"
            ));
        }
        let out = self
            .git_command(&["config", "--local", key, value])
            .output()
            .map_err(|err| format!("spawn git config --local failed: {err}"))?;
        if !out.status.success() {
            return Err(format!(
                "git config --local {key} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }

    /// 仅从单仓 `--local` 移除白名单身份键（键不存在时幂等返回 `Ok(())`）
    pub fn unset_local_identity_key(&self, key: &str) -> Result<(), String> {
        if !is_allowed_repo_identity_git_key(key) {
            return Err(format!(
                "refused to unset non-allowlisted git config key '{key}'"
            ));
        }
        let out = self
            .git_command(&["config", "--local", "--unset-all", key])
            .output()
            .map_err(|err| format!("spawn git config --local --unset-all failed: {err}"))?;
        // Git 退出码 5 表示目标键本就不存在，按幂等成功处理
        if out.status.success() || out.status.code() == Some(5) {
            return Ok(());
        }
        Err(format!(
            "git config --local --unset-all {key} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// 宿主 `~/.gitconfig` 只读审计摘要（仅保留存在性、字节大小、修改时间与 SHA-256 摘要，绝不存储或打印原文）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostGitConfigAuditSnapshot {
    pub exists: bool,
    pub byte_len: Option<u64>,
    pub modified_unix_nanos: Option<u128>,
    pub sha256_hex: Option<String>,
}

/// 对指定配置文件路径执行纯只读元数据与哈希审计（不存在返回 `Ok(exists=false)`，读取异常返回 `Err` 显式报错）
pub fn audit_gitconfig_file_readonly(path: &Path) -> Result<HostGitConfigAuditSnapshot, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(HostGitConfigAuditSnapshot {
                exists: false,
                byte_len: None,
                modified_unix_nanos: None,
                sha256_hex: None,
            });
        }
        Err(err) => {
            return Err(format!(
                "failed to stat gitconfig file '{}' (kind={:?}): {err}",
                path.display(),
                err.kind()
            ));
        }
    }

    let meta = fs::metadata(path).map_err(|err| {
        format!(
            "failed to resolve gitconfig metadata '{}' (kind={:?}): {err}",
            path.display(),
            err.kind()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "gitconfig audit target '{}' is not a regular file",
            path.display()
        ));
    }

    let bytes = fs::read(path).map_err(|err| {
        format!(
            "failed to read gitconfig file '{}' for audit (kind={:?}): {err}",
            path.display(),
            err.kind()
        )
    })?;
    let modified_unix_nanos = meta
        .modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_nanos());
    let digest = sha256_hex(&bytes);
    drop(bytes);

    Ok(HostGitConfigAuditSnapshot {
        exists: true,
        byte_len: Some(meta.len()),
        modified_unix_nanos,
        sha256_hex: Some(digest),
    })
}

/// 对宿主 `~/.gitconfig` 执行纯只读存在性、大小、修改时间与哈希审计（读取异常显式返回 `Err`，绝不打印原文）
pub fn audit_host_gitconfig_readonly() -> Result<HostGitConfigAuditSnapshot, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            "unable to resolve host HOME or USERPROFILE directory for ~/.gitconfig audit"
                .to_string()
        })?;
    audit_gitconfig_file_readonly(&home.join(".gitconfig"))
}

/// 断言给定路径字符串已归一化且不含空 OsStr 异常（便于辅助跨平台路径断言）
pub fn is_non_empty_os_str(val: &OsStr) -> bool {
    !val.is_empty()
}
