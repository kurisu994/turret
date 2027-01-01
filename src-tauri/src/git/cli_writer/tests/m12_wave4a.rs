//! M1.2 Wave 4A 后端完整单元与双 bare 远端集成测试套件：
//! - `c08_remotes`：Remotes 只读与 Add / Edit Fetch & Push URL / 恢复 Push 继承 / 多值 URL / 凭据脱敏 /
//!   Rename / Prune（Q12 绝不动标签及其他远端）/ Delete / 重名拒绝 / 旧配置拒绝 / 鉴权与不可达失败 / 取消重扫；
//! - `c09_tags`：Tags 只读与轻量 / 附注（多行与 `#` 特殊字符）/ SSH 签名附注标签（临时密钥隔离 + `allowedSignersFile`）/
//!   同名本地分支与标签并存不混淆 / 检出标签进入分离头 / 重名与变旧目标拒绝 / 本地删除不碰远端 /
//!   远端删除不碰本地且不误删远端同名分支 / 单推与 Push Tags 不夹带分支与局部拒绝逐 ref 汇报 / 取消与 porcelain 单测。
//!
//! 严守 D0 隔离红线、零新增平台 `#[cfg]` 分支与 `tokio::runtime::Builder`（零 Tokio 宏）。

use super::*;
use crate::commands;
use crate::ipc::{
    PrepareTagDeleteRemoteRequest, RemoteAddRequest, RemoteDeleteRequest, RemoteListRequest,
    RemotePruneRequest, RemoteRenameRequest, RemoteSetUrlRequest, TagCreateRequest,
    TagDeleteLocalRequest, TagDeleteRemoteRequest, TagKind, TagListRequest, TagPushExpectedRef,
    TagPushMode, TagPushRefStatus, TagPushRequest, TagSignatureStatus,
};

mod c08_remotes;
mod c09_tags;
mod r2_remotes_fixes;
mod r2_tags_fixes;
mod r3_remotes_fixes;
mod r3_tags_fixes;
mod r4_remotes_fixes;
mod r4_tags_fixes;
mod r5_fixes;
mod r6_remotes_fixes;
mod r6_tags_fixes;
mod r7_fixes;

/// 构造多线程 Tokio 运行时（零 `#[tokio::test]` 与 Tokio 宏）
pub(super) fn build_wave4a_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime for wave4a")
}

/// 独立临时目录双 bare 远端测试夹具（完全隔离宿主 HOME/XDG/GIT_CONFIG_* 与应用数据目录）
pub(super) struct DualBareRemotesFixture {
    pub root: ExclusiveTempDir,
    pub bare_a: PathBuf,
    pub bare_b: PathBuf,
    pub work_repo: PathBuf,
    pub home_dir: PathBuf,
    xdg_dir: PathBuf,
    empty_gitconfig: PathBuf,
    pub active_app_data: PathBuf,
    pub env_state: EnvFixState,
}

impl DualBareRemotesFixture {
    pub fn new(prefix: &str) -> Self {
        let root = ExclusiveTempDir::new_or_panic(prefix);
        let bare_a = root.path().join("bare-a.git");
        let bare_b = root.path().join("bare-b.git");
        let work_repo = root.path().join("work-repo");
        let home_dir = root.path().join("iso-home");
        let xdg_dir = root.path().join("iso-xdg");
        let empty_gitconfig = root.path().join("empty.gitconfig");
        let active_app_data = root.path().join("active-app-data");

        for dir in [
            &bare_a,
            &bare_b,
            &work_repo,
            &home_dir,
            &xdg_dir,
            &active_app_data,
        ] {
            fs::create_dir_all(dir).expect("create fixture directory");
        }
        fs::write(&empty_gitconfig, b"").expect("create empty.gitconfig");
        let env_state = EnvFixState::new();

        let fx = Self {
            root,
            bare_a,
            bare_b,
            work_repo,
            home_dir,
            xdg_dir,
            empty_gitconfig,
            active_app_data,
            env_state,
        };

        fx.git_ok_in(&fx.bare_a, &["init", "--bare", "--template=", "-b", "main"]);
        fx.git_ok_in(&fx.bare_b, &["init", "--bare", "--template=", "-b", "main"]);
        fx.git_ok_in(&fx.work_repo, &["init", "--template=", "-b", "main"]);
        fx.configure_repo(&fx.work_repo);

        fs::write(fx.work_repo.join("README.md"), b"wave4a base\n").expect("write README.md");
        fx.git_ok_in(&fx.work_repo, &["add", "README.md"]);
        fx.git_ok_in(&fx.work_repo, &["commit", "-m", "feat: commit A"]);

        fs::write(fx.work_repo.join("app.txt"), b"v2 content\n").expect("write app.txt");
        fx.git_ok_in(&fx.work_repo, &["add", "app.txt"]);
        fx.git_ok_in(&fx.work_repo, &["commit", "-m", "feat: commit B"]);

        fx
    }

    pub fn configure_repo(&self, repo_dir: &Path) {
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

    pub fn create_app_state(&self) -> crate::AppState {
        let state = crate::AppState::with_data_dir(&self.active_app_data);
        state.set_git_env_overrides(self.isolated_git_envs());
        state
    }

    pub fn git_ok_in(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        let envs = self.isolated_git_envs();
        let out = build_isolated_test_git_cmd(&self.env_state, cwd, args, &envs)
            .output()
            .expect("run isolated git in wave4a fixture");
        assert!(
            out.status.success(),
            "git {args:?} in {} failed:\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    /// 显式带 `--no-optional-locks` 与 `GIT_OPTIONAL_LOCKS=0` 的只读探针
    pub fn git_readonly_in(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        let mut envs = self.isolated_git_envs();
        envs.push((OsString::from("GIT_OPTIONAL_LOCKS"), OsString::from("0")));
        let mut full_args: Vec<&str> = Vec::with_capacity(args.len() + 1);
        if !args.contains(&"--no-optional-locks") {
            full_args.push("--no-optional-locks");
        }
        full_args.extend_from_slice(args);
        build_isolated_test_git_cmd(&self.env_state, cwd, &full_args, &envs)
            .output()
            .expect("run isolated readonly git probe")
    }

    pub fn git_readonly_stdout_in(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.git_readonly_in(cwd, args);
        assert!(
            out.status.success(),
            "readonly git {args:?} in {} failed:\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub fn bare_a_url(&self) -> String {
        self.bare_a.to_string_lossy().into_owned()
    }

    pub fn bare_b_url(&self) -> String {
        self.bare_b.to_string_lossy().into_owned()
    }
}

/// 校验流式同步帧序列号严格递增且恰有一条预期终态帧（`Completed` 或 `Cancelled`）
pub(super) fn assert_sync_stream_terminal(
    frames: &[SyncStreamFrame],
    expected_op_id: &str,
    expect_cancelled: bool,
) {
    assert!(
        !frames.is_empty(),
        "sync stream for '{expected_op_id}' must emit at least one frame"
    );
    let mut prev_seq = 0u64;
    let mut terminal_count = 0usize;
    for (idx, frame) in frames.iter().enumerate() {
        let (op_id, seq, is_terminal) = match frame {
            SyncStreamFrame::Progress {
                operation_id, seq, ..
            }
            | SyncStreamFrame::AuthWaiting {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, false),
            SyncStreamFrame::Completed {
                operation_id, seq, ..
            }
            | SyncStreamFrame::Failed {
                operation_id, seq, ..
            }
            | SyncStreamFrame::Cancelled { operation_id, seq } => {
                (operation_id.as_str(), *seq, true)
            }
        };
        assert_eq!(op_id, expected_op_id);
        assert!(seq > prev_seq, "frame seq must strictly increase");
        prev_seq = seq;
        if is_terminal {
            terminal_count += 1;
            assert_eq!(idx, frames.len() - 1, "terminal frame must be last");
        }
    }
    assert_eq!(terminal_count, 1, "must emit exactly one terminal frame");
    if expect_cancelled {
        assert!(
            matches!(frames.last(), Some(SyncStreamFrame::Cancelled { .. })),
            "expected Cancelled terminal frame, got {:?}",
            frames.last()
        );
    } else {
        assert!(
            matches!(frames.last(), Some(SyncStreamFrame::Completed { .. })),
            "expected Completed terminal frame, got {:?}",
            frames.last()
        );
    }
}
