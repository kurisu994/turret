//! 确定性 Git 测试仓库夹具与 PRNG 生成器（纯 std + platform 抽象，无平台条件编译分支）

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use turret_lib::platform::{
    build_git_command_spec, build_std_command_os, current_platform, default_git_program,
    path_buf_from_raw_bytes, set_executable_permissions, AuthMode, ExclusiveTempDir, OsCommandSpec,
    PathResolutionMode,
};

const BASE_COMMIT_TIMESTAMP: u64 = 1_700_000_000;

/// 纯标准库实现的 SplitMix64 确定性伪随机数生成器
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// 使用固定 64 位种子初始化生成器
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// 生成下一个确定性 64 位无符号整数
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// 生成 `[0, upper_exclusive)` 范围内的确定性下标
    pub fn next_usize(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive <= 1 {
            return 0;
        }
        (self.next_u64() % (upper_exclusive as u64)) as usize
    }

    /// 生成指定长度的确定性十六进制标识符
    pub fn next_hex(&mut self, len: usize) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(len);
        while out.len() < len {
            let val = self.next_u64();
            for shift in (0..16).map(|i| i * 4) {
                if out.len() >= len {
                    break;
                }
                let nibble = ((val >> shift) & 0x0f) as usize;
                out.push(HEX[nibble] as char);
            }
        }
        out
    }
}

/// Hook 夹具类型，用于验证提交钩子修改索引与阻断行为
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureHookKind {
    PreCommitModifyIndexAndReject,
    CommitMsgReject,
    PreCommitSuccess,
}

/// 在系统临时目录内完全隔离的确定性 Git 夹具仓库（Drop 时由 `ExclusiveTempDir` 自动清理）
pub struct FixtureRepo {
    _root_guard: ExclusiveTempDir,
    root_dir: PathBuf,
    main_repo_dir: PathBuf,
    active_dir: PathBuf,
    empty_gitconfig: PathBuf,
    commit_step: AtomicU64,
}

impl FixtureRepo {
    /// 返回当前测试关注的工作区路径（linked worktree 夹具指向联动工作树目录）
    pub fn path(&self) -> &Path {
        &self.active_dir
    }

    /// 返回当前测试关注的工作树路径
    pub fn worktree_path(&self) -> &Path {
        &self.active_dir
    }

    /// 返回隔离夹具的根目录路径
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// 返回主仓库目录路径（非 linked worktree 时与 `path()` 相同）
    pub fn main_repo_path(&self) -> &Path {
        &self.main_repo_dir
    }

    /// 构造受控隔离环境下的 Git 命令（注入空全局/系统配置与固定身份环境变量）
    pub fn git_command(&self, args: &[&str]) -> Command {
        self.git_command_in(&self.active_dir, args)
    }

    /// 在指定工作目录下构造受控隔离环境下的 Git 命令（强制校验规范化仓库边界与参数标志覆写）
    pub fn git_command_in(&self, dir: &Path, args: &[&str]) -> Command {
        let os_args: Vec<&OsStr> = args.iter().map(|s| OsStr::new(*s)).collect();
        if !is_git_init_command(args) {
            self.assert_git_dir_within_root(dir, &os_args);
        }
        self.raw_git_command_in(dir, &os_args)
    }

    fn raw_git_command_in(&self, dir: &Path, args: &[&OsStr]) -> Command {
        let canonical_root =
            fs::canonicalize(&self.root_dir).expect("canonicalize fixture root_dir");
        let canonical_dir = fs::canonicalize(dir).unwrap_or_else(|err| {
            panic!(
                "failed to canonicalize fixture git cwd {}: {err}",
                dir.display()
            )
        });
        assert!(
            canonical_dir.starts_with(&canonical_root),
            "git cwd {} escaped fixture root {}",
            canonical_dir.display(),
            canonical_root.display()
        );
        validate_git_args_within_root(&canonical_root, &canonical_dir, args);

        let template_spec = build_git_command_spec(
            current_platform(),
            None,
            &[],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let spec = OsCommandSpec {
            program: OsString::from(default_git_program(current_platform())),
            args: args.iter().map(|arg| (*arg).to_os_string()).collect(),
            cwd: Some(dir.to_path_buf()),
            policy: template_spec.policy,
        };
        let mut cmd = build_std_command_os(&spec);
        let ts = BASE_COMMIT_TIMESTAMP + self.commit_step.load(Ordering::Relaxed);
        let timestamp = format!("{ts} +0000");
        cmd.env("GIT_DEFAULT_HASH", "sha1");
        cmd.env("GIT_CONFIG_GLOBAL", &self.empty_gitconfig);
        cmd.env("GIT_CONFIG_SYSTEM", &self.empty_gitconfig);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("GIT_AUTHOR_NAME", "Turret Fixture");
        cmd.env("GIT_AUTHOR_EMAIL", "fixture@turret.local");
        cmd.env("GIT_AUTHOR_DATE", &timestamp);
        cmd.env("GIT_COMMITTER_NAME", "Turret Fixture");
        cmd.env("GIT_COMMITTER_EMAIL", "fixture@turret.local");
        cmd.env("GIT_COMMITTER_DATE", &timestamp);
        cmd
    }

    /// 构造未产生任何提交的空仓库（Unborn HEAD）
    pub fn empty_unborn(seed: u64) -> Self {
        let _ = SplitMix64::new(seed);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);
        repo
    }

    /// 构造包含确定性基线提交的常规干净仓库
    pub fn normal_repo(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        let tag = rng.next_hex(12);
        repo.write_repo_file(
            "README.md",
            format!("# Turret Fixture ({tag})\n\nSeed: {seed}\n").as_bytes(),
        );
        repo.write_repo_file(
            "src/lib.rs",
            format!("pub fn fixture_tag() -> &'static str {{\n    \"{tag}\"\n}}\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: initial seeded commit"]);

        let tag2 = rng.next_hex(12);
        repo.write_repo_file(
            "src/main.rs",
            format!("fn main() {{\n    let _ = \"{tag2}\";\n}}\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "feat: add main entrypoint"]);
        repo
    }

    /// 构造处于 Detached HEAD 状态的仓库（指向 `HEAD~1` 提交 OID）
    pub fn detached_head(seed: u64) -> Self {
        let repo = Self::normal_repo(seed);
        repo.run_git_ok(&["checkout", "--detach", "HEAD~1"]);
        repo
    }

    /// 构造同时包含同路径半暂存（A->B 已暂存 + B->C 未暂存）、未跟踪、新增、修改、删除与重命名的工作区
    pub fn partial_staged(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(10);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        repo.write_repo_file(
            "partial.txt",
            format!("line 1\nversion A ({tag})\nline 3\n").as_bytes(),
        );
        repo.write_repo_file(
            "modified_staged.txt",
            format!("staged base ({tag})\n").as_bytes(),
        );
        repo.write_repo_file(
            "unstaged_only.txt",
            format!("unstaged base ({tag})\n").as_bytes(),
        );
        repo.write_repo_file(
            "deleted_file.txt",
            format!("to be deleted ({tag})\n").as_bytes(),
        );
        repo.write_repo_file(
            "old_rename.txt",
            format!("stable payload for rename detection ({tag})\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: base tree for partial_staged"]);

        // 同路径 A->B 暂存 + B->C 未暂存
        repo.write_repo_file(
            "partial.txt",
            format!("line 1\nversion B ({tag})\nline 3\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "partial.txt"]);
        repo.write_repo_file(
            "partial.txt",
            format!("line 1\nversion C ({tag})\nline 3\n").as_bytes(),
        );

        // 未跟踪文件
        repo.write_repo_file(
            "untracked_file.txt",
            format!("untracked ({tag})\n").as_bytes(),
        );

        // 已暂存新增文件
        repo.write_repo_file("added_file.txt", format!("added ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "added_file.txt"]);

        // 已暂存修改 + 未暂存修改
        repo.write_repo_file(
            "modified_staged.txt",
            format!("staged updated ({tag})\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "modified_staged.txt"]);
        repo.write_repo_file(
            "unstaged_only.txt",
            format!("unstaged updated ({tag})\n").as_bytes(),
        );

        // 已暂存删除
        repo.run_git_ok(&["rm", "deleted_file.txt"]);

        // 已暂存重命名
        repo.run_git_ok(&["mv", "old_rename.txt", "new_rename.txt"]);
        repo
    }

    /// 构造处于 Merge 冲突状态的仓库（含多个按路径可排序的冲突文件）
    pub fn merge_conflict(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(8);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        repo.write_repo_file("a_conflict.txt", b"base a\n");
        repo.write_repo_file("z_conflict.txt", b"base z\n");
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: merge base"]);

        repo.run_git_ok(&["checkout", "-b", "feature"]);
        repo.write_repo_file("a_conflict.txt", format!("feature a ({tag})\n").as_bytes());
        repo.write_repo_file("z_conflict.txt", format!("feature z ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "feat: feature changes"]);

        repo.run_git_ok(&["checkout", "main"]);
        repo.write_repo_file("a_conflict.txt", format!("main a ({tag})\n").as_bytes());
        repo.write_repo_file("z_conflict.txt", format!("main z ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "fix: main changes"]);

        repo.run_git_expect_conflict(&["merge", "feature"]);
        repo
    }

    /// 构造处于 Rebase 冲突状态的仓库（第 2/2 步触发冲突以验证进度计数）
    pub fn rebase_conflict(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(8);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        repo.write_repo_file("conflict.txt", b"base line\n");
        repo.write_repo_file("other.txt", b"other base\n");
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: rebase base"]);

        repo.run_git_ok(&["checkout", "-b", "topic"]);
        repo.write_repo_file("topic_step1.txt", format!("step 1 ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "feat: topic step 1"]);

        repo.write_repo_file("conflict.txt", format!("topic line ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "feat: topic step 2"]);

        repo.run_git_ok(&["checkout", "main"]);
        repo.write_repo_file("conflict.txt", format!("main line ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "fix: main diverges"]);

        repo.run_git_ok(&["checkout", "topic"]);
        repo.run_git_expect_conflict(&["rebase", "main"]);
        repo
    }

    /// 构造处于 Cherry-pick 冲突状态的仓库
    pub fn cherry_pick_conflict(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(8);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        repo.write_repo_file("conflict.txt", b"base line\n");
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: cherry-pick base"]);

        repo.run_git_ok(&["checkout", "-b", "side"]);
        repo.write_repo_file("conflict.txt", format!("side line ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "feat: side commit"]);
        let side_sha = repo.run_git_stdout(&["rev-parse", "HEAD"]);

        repo.run_git_ok(&["checkout", "main"]);
        repo.write_repo_file("conflict.txt", format!("main line ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "fix: main diverges"]);

        repo.run_git_expect_conflict(&["cherry-pick", side_sha.trim()]);
        repo
    }

    /// 构造处于 Revert 冲突状态的仓库
    pub fn revert_conflict(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(8);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        repo.write_repo_file("conflict.txt", b"head\nbase\ntail\n");
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: revert base"]);

        repo.write_repo_file(
            "conflict.txt",
            format!("head\nsecond ({tag})\ntail\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "feat: target commit to revert"]);
        let target_sha = repo.run_git_stdout(&["rev-parse", "HEAD"]);

        repo.write_repo_file(
            "conflict.txt",
            format!("head\nthird ({tag})\ntail\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "fix: overwrite same hunk"]);

        repo.run_git_expect_conflict(&["revert", target_sha.trim()]);
        repo
    }

    /// 构造多提交 Cherry-pick 冲突夹具（真实生成 `.git/sequencer/todo`）
    pub fn multi_cherry_pick_conflict(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(8);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        repo.write_repo_file("conflict.txt", b"base line\n");
        repo.write_repo_file("step2.txt", b"base step 2\n");
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: multi cherry-pick base"]);

        repo.run_git_ok(&["checkout", "-b", "side"]);
        repo.write_repo_file("conflict.txt", format!("side step 1 ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "conflict.txt"]);
        repo.run_git_commit(&["commit", "-m", "feat: side step 1"]);
        let c1 = repo.run_git_stdout(&["rev-parse", "HEAD"]);

        repo.write_repo_file("step2.txt", format!("side step 2 ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "step2.txt"]);
        repo.run_git_commit(&["commit", "-m", "feat: side step 2"]);
        let c2 = repo.run_git_stdout(&["rev-parse", "HEAD"]);

        repo.run_git_ok(&["checkout", "main"]);
        repo.write_repo_file(
            "conflict.txt",
            format!("main diverges ({tag})\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "conflict.txt"]);
        repo.run_git_commit(&["commit", "-m", "fix: main diverges"]);

        repo.run_git_expect_conflict(&["cherry-pick", c1.trim(), c2.trim()]);
        repo
    }

    /// 构造多提交 Revert 冲突夹具（真实生成 `.git/sequencer/todo`）
    pub fn multi_revert_conflict(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(8);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        repo.write_repo_file("conflict.txt", b"head\nbase\ntail\n");
        repo.write_repo_file("step1.txt", b"step1 base\n");
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: multi revert base"]);

        repo.write_repo_file("step1.txt", format!("step1 change ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "step1.txt"]);
        repo.run_git_commit(&["commit", "-m", "feat: step1 commit"]);
        let c1 = repo.run_git_stdout(&["rev-parse", "HEAD"]);

        repo.write_repo_file(
            "conflict.txt",
            format!("head\nsecond ({tag})\ntail\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "conflict.txt"]);
        repo.run_git_commit(&["commit", "-m", "feat: target commit to revert"]);
        let c2 = repo.run_git_stdout(&["rev-parse", "HEAD"]);

        repo.write_repo_file(
            "conflict.txt",
            format!("head\nthird ({tag})\ntail\n").as_bytes(),
        );
        repo.run_git_ok(&["add", "conflict.txt"]);
        repo.run_git_commit(&["commit", "-m", "fix: overwrite same hunk"]);

        repo.run_git_expect_conflict(&["revert", c2.trim(), c1.trim()]);
        repo
    }

    /// 构造处于 `git rebase --apply` 冲突状态的仓库（生成 `.git/rebase-apply/rebasing`）
    pub fn rebase_apply_conflict(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(8);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        repo.write_repo_file("conflict.txt", b"base line\n");
        repo.write_repo_file("other.txt", b"other base\n");
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: rebase-apply base"]);

        repo.run_git_ok(&["checkout", "-b", "topic"]);
        repo.write_repo_file("topic_step1.txt", format!("step 1 ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "feat: topic step 1"]);

        repo.write_repo_file("conflict.txt", format!("topic line ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "feat: topic step 2"]);

        repo.run_git_ok(&["checkout", "main"]);
        repo.write_repo_file("conflict.txt", format!("main line ({tag})\n").as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "fix: main diverges"]);

        repo.run_git_ok(&["checkout", "topic"]);
        repo.run_git_expect_conflict(&["rebase", "--apply", "main"]);
        repo
    }

    /// 构造带联动工作树（linked worktree）的仓库，`path()` 指向联动工作树子目录
    pub fn linked_worktree(seed: u64) -> Self {
        let mut repo = Self::normal_repo(seed);
        let linked_dir = repo.root_dir.join("linked-wt");
        repo.run_git_in_ok(
            &repo.main_repo_dir,
            &["worktree", "add", "-b", "wt-branch", "../linked-wt", "main"],
        );
        repo.active_dir = linked_dir;
        repo
    }

    /// 构造带指定本地 Git Hook 脚本文本并设置可执行权限的仓库
    pub fn with_hook(seed: u64, hook_kind: FixtureHookKind) -> Self {
        let repo = Self::normal_repo(seed);
        let hooks_dir = repo.main_repo_dir.join(".git").join("hooks");
        fs::create_dir_all(&hooks_dir).expect("create hooks dir");

        let (hook_name, script_body) = match hook_kind {
            FixtureHookKind::PreCommitModifyIndexAndReject => (
                "pre-commit",
                concat!(
                    "#!/bin/sh\n",
                    "echo \"hook modified index\" > hook_generated.txt\n",
                    "git add hook_generated.txt\n",
                    "echo \"pre-commit hook rejected\" >&2\n",
                    "exit 1\n",
                ),
            ),
            FixtureHookKind::CommitMsgReject => (
                "commit-msg",
                "#!/bin/sh\necho \"commit-msg hook rejected\" >&2\nexit 1\n",
            ),
            FixtureHookKind::PreCommitSuccess => ("pre-commit", "#!/bin/sh\nexit 0\n"),
        };

        let hook_path = hooks_dir.join(hook_name);
        fs::write(&hook_path, script_body).expect("write git hook script");
        set_executable_permissions(&hook_path).expect("set executable hook permissions");

        repo.write_repo_file("hook_target.txt", b"pending staged change for hook test\n");
        repo.run_git_ok(&["add", "hook_target.txt"]);
        repo
    }

    /// 构造存在 `.git/index.lock` 锁文件的仓库
    pub fn with_index_lock(seed: u64) -> Self {
        let repo = Self::normal_repo(seed);
        let lock_path = repo.main_repo_dir.join(".git").join("index.lock");
        fs::write(&lock_path, b"external lock holder\n").expect("create index.lock");
        repo
    }

    /// 构造包含全部 6 种有效可解码格式（PNG/JPG/SVG/WebP/GIF/ICO）各 3 个不同尺寸/体积版本（HEAD/Index/工作区）、独立图片纯权限变更、纯重命名与改名同时改内容的仓库
    pub fn media_and_metadata(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let tag = rng.next_hex(8);
        let accent = (rng.next_u64() & 0xff) as u8;
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        // 1. HEAD 版本（全部 6 种媒体格式均使用有效可解码样本）
        repo.write_repo_file(
            "assets/sample.png",
            &make_minimal_png(2, 2, [accent, 0x60, 0xd0, 0xff]),
        );
        repo.write_repo_file("assets/sample.jpg", &make_valid_baseline_jpeg(6, 5));
        repo.write_repo_file(
            "assets/sample.svg",
            make_valid_svg(
                16,
                16,
                &tag,
                r##"<rect width="16" height="16" fill="#2563eb"/>"##,
            )
            .as_bytes(),
        );
        repo.write_repo_file("assets/sample.webp", &make_valid_vp8l_webp(4, 4, accent));
        repo.write_repo_file(
            "assets/sample.gif",
            &make_valid_gif(2, 2, [0x00, 0x00, 0x00], [accent, 0xff, 0xff]),
        );
        repo.write_repo_file(
            "assets/sample.ico",
            &make_valid_ico(&[(16, 16, [accent, 0x80, 0xc0, 0xff])]),
        );
        repo.write_repo_file(
            "assets/mode_only.gif",
            &make_valid_gif(2, 2, [0x00, 0x00, 0x00], [0xff, 0xff, 0xff]),
        );
        repo.write_repo_file("scripts/run.sh", b"#!/bin/sh\necho turret\n");
        repo.write_repo_file(
            "docs/original.md",
            format!("# Pure Rename Target ({tag})\n").as_bytes(),
        );
        let mut modify_rename_lines: Vec<String> = (1..=12)
            .map(|idx| format!("stable content line {idx:02} ({tag})"))
            .collect();
        let old_modify_rename_body = format!("{}\n", modify_rename_lines.join("\n"));
        repo.write_repo_file(
            "docs/modify_rename_old.md",
            old_modify_rename_body.as_bytes(),
        );
        repo.run_git_ok(&["add", "-A"]);
        repo.run_git_commit(&["commit", "-m", "chore: add media and metadata baseline"]);

        // 纯 mode 100644 -> 100755 变更（脚本与独立 mode_only.gif 保持内容零改动）
        let script_path = repo.main_repo_dir.join("scripts/run.sh");
        set_executable_permissions(&script_path).expect("set script executable permissions");
        repo.run_git_ok(&["update-index", "--chmod=+x", "scripts/run.sh"]);

        let mode_gif_path = repo.main_repo_dir.join("assets/mode_only.gif");
        set_executable_permissions(&mode_gif_path).expect("set gif executable permissions");
        repo.run_git_ok(&["update-index", "--chmod=+x", "assets/mode_only.gif"]);

        // 纯重命名（内容零改动）
        repo.run_git_ok(&["mv", "docs/original.md", "docs/renamed.md"]);

        // 改名同时修改其中一行内容（保留 >50% 相似度，Git 检出 R<score> 且 score < 100）
        repo.run_git_ok(&[
            "mv",
            "docs/modify_rename_old.md",
            "docs/modify_rename_new.md",
        ]);
        modify_rename_lines[5] = format!("modified content line 06 ({tag})");
        let new_modify_rename_body = format!("{}\n", modify_rename_lines.join("\n"));
        repo.write_repo_file(
            "docs/modify_rename_new.md",
            new_modify_rename_body.as_bytes(),
        );
        repo.run_git_ok(&["add", "docs/modify_rename_new.md"]);

        // 2. Index 版本（全部 6 种媒体各自写入第 2 套独立尺寸与字节长度并暂存）
        repo.write_repo_file(
            "assets/sample.png",
            &make_minimal_png(4, 3, [accent.wrapping_add(16), 0x75, 0xb0, 0xff]),
        );
        repo.write_repo_file("assets/sample.jpg", &make_valid_baseline_jpeg(12, 10));
        repo.write_repo_file(
            "assets/sample.svg",
            make_valid_svg(
                24,
                20,
                &tag,
                r##"<rect width="24" height="20" fill="#16a34a"/><circle cx="12" cy="10" r="6" fill="#ffffff"/>"##,
            )
            .as_bytes(),
        );
        repo.write_repo_file(
            "assets/sample.webp",
            &make_valid_vp8l_webp(8, 6, accent.wrapping_add(20)),
        );
        repo.write_repo_file(
            "assets/sample.gif",
            &make_valid_gif(5, 4, [0x10, 0x20, 0x30], [0xff, accent, 0x40]),
        );
        repo.write_repo_file(
            "assets/sample.ico",
            &make_valid_ico(&[
                (16, 16, [accent, 0x80, 0xc0, 0xff]),
                (32, 32, [accent, 0x40, 0x90, 0xff]),
            ]),
        );
        repo.run_git_ok(&[
            "add",
            "assets/sample.png",
            "assets/sample.jpg",
            "assets/sample.svg",
            "assets/sample.webp",
            "assets/sample.gif",
            "assets/sample.ico",
        ]);

        // 3. Worktree 版本（全部 6 种媒体各自写入第 3 套独立尺寸与字节长度，保留在工作区未暂存）
        repo.write_repo_file(
            "assets/sample.png",
            &make_minimal_png(6, 5, [accent.wrapping_add(32), 0x90, 0x40, 0xff]),
        );
        repo.write_repo_file("assets/sample.jpg", &make_valid_baseline_jpeg(20, 18));
        repo.write_repo_file(
            "assets/sample.svg",
            make_valid_svg(
                32,
                28,
                &tag,
                r##"<rect width="32" height="28" fill="#ea580c"/><circle cx="16" cy="14" r="8" fill="#fef08a"/><path d="M4 24 L28 4" stroke="#1e293b" stroke-width="2"/>"##,
            )
            .as_bytes(),
        );
        repo.write_repo_file(
            "assets/sample.webp",
            &make_valid_vp8l_webp(16, 12, accent.wrapping_add(40)),
        );
        repo.write_repo_file(
            "assets/sample.gif",
            &make_valid_gif(9, 7, [0x20, 0x10, 0x40], [0x40, 0xff, accent]),
        );
        repo.write_repo_file(
            "assets/sample.ico",
            &make_valid_ico(&[
                (16, 16, [accent, 0x80, 0xc0, 0xff]),
                (24, 24, [accent.wrapping_add(24), 0x60, 0xb0, 0xff]),
                (32, 32, [accent, 0x40, 0x90, 0xff]),
            ]),
        );
        repo
    }

    /// 使用 `git fast-import` 高效构造包含分支合并历史、超长行与 >=500 工作区变更的大规模确定性测试仓库
    pub fn large_repo(seed: u64, file_count: usize, commit_count: usize) -> Self {
        Self::large_repo_with_changes(seed, file_count, commit_count, file_count.max(500))
    }

    /// 构造可指定工作区变更数量的大规模确定性测试仓库（涵盖 staged、binary、unstaged modified、untracked 与 >10,000 字符单行）
    pub fn large_repo_with_changes(
        seed: u64,
        file_count: usize,
        commit_count: usize,
        workspace_change_count: usize,
    ) -> Self {
        let mut rng = SplitMix64::new(seed);
        let repo = Self::allocate_root(seed);
        repo.init_git_dir(&repo.main_repo_dir);

        if commit_count == 0 {
            for idx in 0..file_count {
                let path = format!("files/batch_{}/file_{idx:05}.txt", idx / 100);
                let tag = rng.next_hex(12);
                let content = format!("seed={seed} idx={idx} tag={tag}\n");
                repo.write_repo_file(&path, content.as_bytes());
            }
            return repo;
        }

        let mut stream = Vec::with_capacity((file_count + commit_count) * 128);
        let mut next_mark: usize = 1;
        let mut file_paths = Vec::with_capacity(file_count);
        let mut initial_blob_marks = Vec::with_capacity(file_count);

        for idx in 0..file_count {
            let path = format!("files/batch_{}/file_{idx:05}.txt", idx / 100);
            let tag = rng.next_hex(16);
            let payload = format!("seed={seed}\nfile_index={idx}\ntag={tag}\n");
            let mark = next_mark;
            next_mark += 1;
            write_fast_import_blob(&mut stream, mark, payload.as_bytes());
            file_paths.push(path);
            initial_blob_marks.push(mark);
        }

        let long_line_body = format!("seed={seed}_long_{}\n", "x".repeat(12_000));
        let long_line_mark = next_mark;
        next_mark += 1;
        write_fast_import_blob(&mut stream, long_line_mark, long_line_body.as_bytes());

        let has_branch_merge = commit_count >= 4;

        // 1. 初始提交
        let mut main_commit_mark: Option<usize> = {
            let ts = BASE_COMMIT_TIMESTAMP + repo.commit_step.fetch_add(1, Ordering::Relaxed) + 1;
            let commit_mark = next_mark;
            next_mark += 1;
            let msg = format!("chore: large repo initial commit ({file_count} files)");
            write_fast_import_commit_header(
                &mut stream,
                "refs/heads/main",
                commit_mark,
                ts,
                &msg,
                None,
                None,
            );
            for (path, blob_mark) in file_paths.iter().zip(initial_blob_marks.iter()) {
                let _ = writeln!(stream, "M 100644 :{blob_mark} {path}");
            }
            let _ = writeln!(stream, "M 100644 :{long_line_mark} files/long_line.txt");
            let _ = writeln!(stream);
            Some(commit_mark)
        };

        if has_branch_merge {
            // 2. 分支提交 (refs/heads/side)
            let side_tag = rng.next_hex(16);
            let side_payload = format!("seed={seed}\nside_branch_tag={side_tag}\n");
            let side_blob = next_mark;
            next_mark += 1;
            write_fast_import_blob(&mut stream, side_blob, side_payload.as_bytes());

            let ts = BASE_COMMIT_TIMESTAMP + repo.commit_step.fetch_add(1, Ordering::Relaxed) + 1;
            let commit_mark = next_mark;
            next_mark += 1;
            write_fast_import_commit_header(
                &mut stream,
                "refs/heads/side",
                commit_mark,
                ts,
                "feat: side branch commit",
                main_commit_mark,
                None,
            );
            let _ = writeln!(stream, "M 100644 :{side_blob} files/side_branch.txt");
            let _ = writeln!(stream);
            let side_commit_mark = Some(commit_mark);

            // 3. 主干剩余线性提交（留出最后 1 个 merge commit）
            let linear_main_count = commit_count - 3;
            for c_idx in 1..=linear_main_count {
                let ts =
                    BASE_COMMIT_TIMESTAMP + repo.commit_step.fetch_add(1, Ordering::Relaxed) + 1;
                let commit_mark = next_mark;
                next_mark += 1;
                let msg = format!("feat: large repo commit #{c_idx}");
                if file_count > 0 {
                    let target_idx = (c_idx - 1) % file_count;
                    let tag = rng.next_hex(16);
                    let payload = format!("seed={seed}\ncommit_index={c_idx}\ntag={tag}\n");
                    let blob_mark = next_mark;
                    next_mark += 1;
                    write_fast_import_blob(&mut stream, blob_mark, payload.as_bytes());
                    write_fast_import_commit_header(
                        &mut stream,
                        "refs/heads/main",
                        commit_mark,
                        ts,
                        &msg,
                        main_commit_mark,
                        None,
                    );
                    let _ = writeln!(stream, "M 100644 :{blob_mark} {}", file_paths[target_idx]);
                } else {
                    write_fast_import_commit_header(
                        &mut stream,
                        "refs/heads/main",
                        commit_mark,
                        ts,
                        &msg,
                        main_commit_mark,
                        None,
                    );
                }
                let _ = writeln!(stream);
                main_commit_mark = Some(commit_mark);
            }

            // 4. 合并提交（存在 2 个父提交）
            let merge_ts =
                BASE_COMMIT_TIMESTAMP + repo.commit_step.fetch_add(1, Ordering::Relaxed) + 1;
            let merge_mark = next_mark;
            let merge_tag = rng.next_hex(16);
            let merge_payload = format!("seed={seed}\nmerge_tag={merge_tag}\n");
            let merge_blob = merge_mark + 1;
            write_fast_import_blob(&mut stream, merge_blob, merge_payload.as_bytes());
            write_fast_import_commit_header(
                &mut stream,
                "refs/heads/main",
                merge_mark,
                merge_ts,
                "merge: integrate side branch into main",
                main_commit_mark,
                side_commit_mark,
            );
            let _ = writeln!(stream, "M 100644 :{merge_blob} files/side_branch.txt");
            let _ = writeln!(stream);
        } else {
            for c_idx in 1..commit_count {
                let ts =
                    BASE_COMMIT_TIMESTAMP + repo.commit_step.fetch_add(1, Ordering::Relaxed) + 1;
                let commit_mark = next_mark;
                next_mark += 1;
                let msg = format!("feat: large repo commit #{c_idx}");
                if file_count > 0 {
                    let target_idx = (c_idx - 1) % file_count;
                    let tag = rng.next_hex(16);
                    let payload = format!("seed={seed}\ncommit_index={c_idx}\ntag={tag}\n");
                    let blob_mark = next_mark;
                    next_mark += 1;
                    write_fast_import_blob(&mut stream, blob_mark, payload.as_bytes());
                    write_fast_import_commit_header(
                        &mut stream,
                        "refs/heads/main",
                        commit_mark,
                        ts,
                        &msg,
                        main_commit_mark,
                        None,
                    );
                    let _ = writeln!(stream, "M 100644 :{blob_mark} {}", file_paths[target_idx]);
                } else {
                    write_fast_import_commit_header(
                        &mut stream,
                        "refs/heads/main",
                        commit_mark,
                        ts,
                        &msg,
                        main_commit_mark,
                        None,
                    );
                }
                let _ = writeln!(stream);
                main_commit_mark = Some(commit_mark);
            }
        }
        let _ = writeln!(stream, "done");

        let os_args = [OsStr::new("fast-import"), OsStr::new("--quiet")];
        repo.assert_git_dir_within_root(&repo.main_repo_dir, &os_args);
        let mut child = repo
            .git_command_in(&repo.main_repo_dir, &["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn git fast-import");
        {
            let stdin = child.stdin.as_mut().expect("fast-import stdin");
            stdin.write_all(&stream).expect("write fast-import stream");
        }
        let output = child.wait_with_output().expect("wait git fast-import");
        assert!(
            output.status.success(),
            "git fast-import failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        repo.run_git_ok(&["reset", "--hard", "refs/heads/main"]);

        // 在洁净基线后构造确定性工作区变更（staged + unstaged + untracked + 二进制 + 超长行）
        let worktree_tag = rng.next_hex(12);
        repo.write_repo_file(
            "worktree_staged.txt",
            format!("staged worktree change ({worktree_tag})\n").as_bytes(),
        );
        let tail_byte = (seed & 0xff) as u8;
        let bin_bytes = [0x00, 0x89, 0x50, 0x4e, 0x47, 0xff, 0xfe, tail_byte];
        repo.write_repo_file("worktree_binary.bin", &bin_bytes);
        repo.write_repo_file(
            "worktree_long_line.txt",
            format!("worktree_long_{worktree_tag}_{}\n", "y".repeat(12_000)).as_bytes(),
        );

        let mut base_count = 4_usize;
        if file_count > 0 {
            repo.write_repo_file(
                &file_paths[0],
                format!("unstaged modification ({worktree_tag})\n").as_bytes(),
            );
            base_count += 1;
        }
        repo.write_repo_file(
            "worktree_untracked.txt",
            format!("untracked worktree file ({worktree_tag})\n").as_bytes(),
        );

        let remaining = workspace_change_count.saturating_sub(base_count);
        let unstaged_mod_count = file_count.saturating_sub(1).min(remaining / 4);
        for file_path in file_paths.iter().skip(1).take(unstaged_mod_count) {
            let full = repo.main_repo_dir.join(file_path);
            let body = format!("unstaged batch modification ({worktree_tag})\n");
            fs::write(&full, body.as_bytes()).expect("write unstaged modified file");
        }

        let rem_after_mod = remaining.saturating_sub(unstaged_mod_count);
        let staged_text_count = rem_after_mod / 3;
        let staged_bin_count = rem_after_mod / 3;
        let untracked_count = rem_after_mod - staged_text_count - staged_bin_count;

        let mut add_paths: Vec<String> = vec![
            "worktree_staged.txt".to_string(),
            "worktree_binary.bin".to_string(),
            "worktree_long_line.txt".to_string(),
        ];

        if staged_text_count > 0 {
            let staged_dir = repo.main_repo_dir.join("worktree_staged");
            fs::create_dir_all(&staged_dir).expect("create worktree_staged dir");
            for idx in 0..staged_text_count {
                let p = staged_dir.join(format!("item_{idx:04}.txt"));
                let content = format!("staged batch item {idx} ({worktree_tag})\n");
                fs::write(&p, content.as_bytes()).expect("write staged batch item");
            }
            add_paths.push("worktree_staged".to_string());
        }

        if staged_bin_count > 0 {
            let bin_dir = repo.main_repo_dir.join("worktree_binary");
            fs::create_dir_all(&bin_dir).expect("create worktree_binary dir");
            for idx in 0..staged_bin_count {
                let p = bin_dir.join(format!("bin_{idx:04}.bin"));
                let payload = [
                    0x00,
                    0x89,
                    0x50,
                    0x4e,
                    0x47,
                    0xff,
                    (idx & 0xff) as u8,
                    tail_byte,
                ];
                fs::write(&p, payload).expect("write staged binary batch item");
            }
            add_paths.push("worktree_binary".to_string());
        }

        // 所有未跟踪文件放在仓库根目录（或已跟踪子目录），保证 git status --porcelain=v1 -z 逐条列出全部路径
        for idx in 0..untracked_count {
            let p = repo
                .main_repo_dir
                .join(format!("worktree_untracked_{idx:04}.txt"));
            let content = format!("untracked batch item {idx} ({worktree_tag})\n");
            fs::write(&p, content.as_bytes()).expect("write untracked batch item");
        }

        let mut add_args = Vec::with_capacity(1 + add_paths.len());
        add_args.push("add");
        for path in &add_paths {
            add_args.push(path.as_str());
        }
        repo.run_git_ok(&add_args);

        repo
    }

    fn allocate_root(seed: u64) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-fixture-{seed}"));
        let root_dir = root_guard.path().to_path_buf();
        let main_repo_dir = root_dir.join("repo");
        fs::create_dir(&main_repo_dir).expect("create fixture repo directory");
        let empty_gitconfig = root_dir.join("empty.gitconfig");
        fs::write(&empty_gitconfig, b"").expect("create empty isolated gitconfig");

        Self {
            _root_guard: root_guard,
            active_dir: main_repo_dir.clone(),
            root_dir,
            main_repo_dir,
            empty_gitconfig,
            commit_step: AtomicU64::new(0),
        }
    }

    fn init_git_dir(&self, dir: &Path) {
        self.run_git_in_ok(dir, &["init", "--template=", "-b", "main"]);
        self.run_git_in_ok(dir, &["config", "--local", "user.name", "Turret Fixture"]);
        self.run_git_in_ok(
            dir,
            &["config", "--local", "user.email", "fixture@turret.local"],
        );
        self.run_git_in_ok(dir, &["config", "--local", "core.autocrlf", "false"]);
    }

    fn write_repo_file(&self, rel_path: &str, bytes: &[u8]) {
        let rel = Path::new(rel_path);
        assert!(
            !rel.is_absolute(),
            "write_repo_file requires relative path, got {rel_path}"
        );
        assert!(
            !rel.components()
                .any(|comp| matches!(comp, Component::ParentDir)),
            "write_repo_file refuses parent traversal in {rel_path}"
        );
        let canonical_main =
            fs::canonicalize(&self.main_repo_dir).expect("canonicalize main_repo_dir");
        let resolved_target = resolve_canonical_candidate(&canonical_main, rel);
        assert!(
            resolved_target.starts_with(&canonical_main),
            "write_repo_file target {} escaped repo {}",
            resolved_target.display(),
            canonical_main.display()
        );

        let full = self.main_repo_dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs for fixture file");
            let canonical_parent =
                fs::canonicalize(parent).expect("canonicalize parent dir for fixture file");
            assert!(
                canonical_parent.starts_with(&canonical_main),
                "write_repo_file parent {} escaped repo {}",
                canonical_parent.display(),
                canonical_main.display()
            );
        }
        fs::write(&full, bytes).expect("write fixture file");
    }

    fn assert_git_dir_within_root(&self, dir: &Path, args: &[&OsStr]) {
        let canonical_root =
            fs::canonicalize(&self.root_dir).expect("canonicalize fixture root_dir");
        let canonical_dir = fs::canonicalize(dir).unwrap_or_else(|err| {
            panic!(
                "failed to canonicalize fixture git dir {}: {err}",
                dir.display()
            )
        });
        assert!(
            canonical_dir.starts_with(&canonical_root),
            "git dir {} escaped fixture root {}",
            canonical_dir.display(),
            canonical_root.display()
        );
        validate_git_args_within_root(&canonical_root, &canonical_dir, args);

        for query in ["--git-dir", "--git-common-dir", "--show-toplevel"] {
            let out = self
                .raw_git_command_in(
                    dir,
                    &[
                        OsStr::new("--no-optional-locks"),
                        OsStr::new("rev-parse"),
                        OsStr::new(query),
                    ],
                )
                .output()
                .unwrap_or_else(|err| panic!("execute git rev-parse {query}: {err}"));
            assert!(
                out.status.success(),
                "git rev-parse {query} failed in {}: {}",
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
            let trimmed = trim_ascii_whitespace_bytes(&out.stdout);
            let raw_path = path_buf_from_raw_bytes(trimmed).unwrap_or_else(|err| {
                panic!("decode raw path bytes from git rev-parse {query}: {err}");
            });
            let resolved = if raw_path.is_relative() {
                dir.join(&raw_path)
            } else {
                raw_path
            };
            let canonical = fs::canonicalize(&resolved).unwrap_or_else(|err| {
                panic!(
                    "failed to canonicalize {query} {}: {err}",
                    resolved.display()
                )
            });
            assert!(
                canonical.starts_with(&canonical_root),
                "{query} {} escaped fixture root {}",
                canonical.display(),
                canonical_root.display()
            );
        }
    }

    fn run_git_ok(&self, args: &[&str]) -> Output {
        self.run_git_in_ok(&self.active_dir, args)
    }

    fn run_git_in_ok(&self, dir: &Path, args: &[&str]) -> Output {
        let output = self
            .git_command_in(dir, args)
            .output()
            .expect("execute fixture git command");
        assert!(
            output.status.success(),
            "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
            args,
            dir.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn run_git_commit(&self, args: &[&str]) -> Output {
        self.commit_step.fetch_add(1, Ordering::Relaxed);
        self.run_git_ok(args)
    }

    fn run_git_stdout(&self, args: &[&str]) -> String {
        let output = self.run_git_ok(args);
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn run_git_expect_conflict(&self, args: &[&str]) {
        self.commit_step.fetch_add(1, Ordering::Relaxed);
        let output = self
            .git_command_in(&self.active_dir, args)
            .output()
            .expect("execute conflict-inducing git command");
        assert!(
            !output.status.success(),
            "expected git {:?} to produce conflict, but it succeeded",
            args
        );
    }
}

fn trim_ascii_whitespace_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some(&first) = bytes.first() {
        if first.is_ascii_whitespace() {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = bytes.last() {
        if last.is_ascii_whitespace() {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

fn resolve_canonical_candidate(base: &Path, target: &Path) -> PathBuf {
    let abs = if target.is_relative() {
        base.join(target)
    } else {
        target.to_path_buf()
    };
    if let Ok(canon) = fs::canonicalize(&abs) {
        return canon;
    }
    let mut stack: Vec<OsString> = Vec::new();
    let mut prefix_or_root = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => {
                prefix_or_root.push(p.as_os_str());
            }
            Component::RootDir => {
                prefix_or_root.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                stack.pop();
            }
            Component::Normal(part) => {
                stack.push(part.to_os_string());
            }
        }
    }
    let mut normalized = prefix_or_root;
    for part in &stack {
        normalized.push(part);
    }
    if let Ok(canon) = fs::canonicalize(&normalized) {
        return canon;
    }
    let mut probe = normalized;
    let mut tail: Vec<OsString> = Vec::new();
    while !probe.exists() {
        let Some(name) = probe.file_name().map(OsStr::to_os_string) else {
            break;
        };
        tail.push(name);
        if !probe.pop() {
            break;
        }
    }
    let mut resolved = fs::canonicalize(&probe).unwrap_or(probe);
    for name in tail.into_iter().rev() {
        resolved.push(name);
    }
    resolved
}

fn assert_flag_path_within_root(
    canonical_root: &Path,
    effective_cwd: &Path,
    raw_path_bytes: &[u8],
    flag_name: &str,
) -> PathBuf {
    let raw_path = path_buf_from_raw_bytes(raw_path_bytes).unwrap_or_else(|err| {
        panic!("invalid path bytes in git flag {flag_name}: {err}");
    });
    let resolved = resolve_canonical_candidate(effective_cwd, &raw_path);
    assert!(
        resolved.starts_with(canonical_root),
        "git flag {flag_name} target {} escaped fixture root {}",
        resolved.display(),
        canonical_root.display()
    );
    resolved
}

fn validate_git_args_within_root(canonical_root: &Path, dir: &Path, args: &[&OsStr]) {
    let mut effective_cwd = dir.to_path_buf();
    let mut in_top_level = true;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i];
        let bytes = arg.as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        if in_top_level {
            if bytes == b"--git-dir" {
                let next = args
                    .get(i + 1)
                    .expect("git --git-dir flag requires path argument");
                assert_flag_path_within_root(
                    canonical_root,
                    &effective_cwd,
                    next.as_encoded_bytes(),
                    "--git-dir",
                );
                i += 2;
                continue;
            }
            if let Some(val) = bytes.strip_prefix(b"--git-dir=") {
                assert_flag_path_within_root(canonical_root, &effective_cwd, val, "--git-dir=");
                i += 1;
                continue;
            }
            if bytes == b"--work-tree" {
                let next = args
                    .get(i + 1)
                    .expect("git --work-tree flag requires path argument");
                assert_flag_path_within_root(
                    canonical_root,
                    &effective_cwd,
                    next.as_encoded_bytes(),
                    "--work-tree",
                );
                i += 2;
                continue;
            }
            if let Some(val) = bytes.strip_prefix(b"--work-tree=") {
                assert_flag_path_within_root(canonical_root, &effective_cwd, val, "--work-tree=");
                i += 1;
                continue;
            }
            if bytes == b"-C" {
                let next = args.get(i + 1).expect("git -C flag requires path argument");
                effective_cwd = assert_flag_path_within_root(
                    canonical_root,
                    &effective_cwd,
                    next.as_encoded_bytes(),
                    "-C",
                );
                i += 2;
                continue;
            }
            if let Some(val) = bytes.strip_prefix(b"-C") {
                if !val.is_empty() {
                    effective_cwd = assert_flag_path_within_root(
                        canonical_root,
                        &effective_cwd,
                        val,
                        "-C<dir>",
                    );
                    i += 1;
                    continue;
                }
            }
            if matches!(
                bytes,
                b"-c"
                    | b"--namespace"
                    | b"--super-prefix"
                    | b"--exec-path"
                    | b"--config-env"
                    | b"--list-cmds"
            ) {
                i += 2;
                continue;
            }
            if !bytes.starts_with(b"-") {
                in_top_level = false;
            }
        }
        i += 1;
    }
}

fn is_git_init_command(args: &[&str]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if matches!(
            arg,
            "-c" | "-C"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--super-prefix"
                | "--exec-path"
                | "--config-env"
                | "--list-cmds"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return arg == "init";
    }
    false
}

fn write_fast_import_blob(stream: &mut Vec<u8>, mark: usize, bytes: &[u8]) {
    let _ = writeln!(stream, "blob");
    let _ = writeln!(stream, "mark :{mark}");
    let _ = writeln!(stream, "data {}", bytes.len());
    stream.extend_from_slice(bytes);
    let _ = writeln!(stream);
}

fn write_fast_import_commit_header(
    stream: &mut Vec<u8>,
    ref_name: &str,
    mark: usize,
    timestamp: u64,
    message: &str,
    from_mark: Option<usize>,
    merge_mark: Option<usize>,
) {
    let _ = writeln!(stream, "commit {ref_name}");
    let _ = writeln!(stream, "mark :{mark}");
    let _ = writeln!(
        stream,
        "author Turret Fixture <fixture@turret.local> {timestamp} +0000"
    );
    let _ = writeln!(
        stream,
        "committer Turret Fixture <fixture@turret.local> {timestamp} +0000"
    );
    let msg_bytes = message.as_bytes();
    let _ = writeln!(stream, "data {}", msg_bytes.len());
    stream.extend_from_slice(msg_bytes);
    let _ = writeln!(stream);
    if let Some(prev) = from_mark {
        let _ = writeln!(stream, "from :{prev}");
    }
    if let Some(merge) = merge_mark {
        let _ = writeln!(stream, "merge :{merge}");
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1 = 1_u32;
    let mut s2 = 0_u32;
    for &byte in data {
        s1 = (s1 + u32::from(byte)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).expect("png chunk fits u32");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);

    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(&chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn make_minimal_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut out, *b"IHDR", &ihdr);

    let row_bytes = 1 + (width as usize) * 4;
    let mut row = Vec::with_capacity(row_bytes);
    row.push(0x00);
    for _ in 0..width {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity((height as usize) * row_bytes);
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }

    let mut zlib = Vec::with_capacity(2 + raw.len() + 16);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0usize;
    while offset < raw.len() || offset == 0 {
        let remaining = raw.len() - offset;
        let block_len = remaining.min(u16::MAX as usize);
        let is_final = offset + block_len == raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = block_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..(offset + block_len)]);
        offset += block_len;
        if raw.is_empty() {
            break;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut out, *b"IDAT", &zlib);

    push_png_chunk(&mut out, *b"IEND", &[]);
    out
}

struct JpegBitWriter {
    bytes: Vec<u8>,
    acc: u8,
    bits_in_acc: u8,
}

impl JpegBitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            acc: 0,
            bits_in_acc: 0,
        }
    }

    fn write_bits(&mut self, value: u16, count: u8) {
        for shift in (0..count).rev() {
            let bit = ((value >> shift) & 1) as u8;
            self.acc = (self.acc << 1) | bit;
            self.bits_in_acc += 1;
            if self.bits_in_acc == 8 {
                self.push_byte_stuffed(self.acc);
                self.acc = 0;
                self.bits_in_acc = 0;
            }
        }
    }

    fn push_byte_stuffed(&mut self, byte: u8) {
        self.bytes.push(byte);
        if byte == 0xff {
            self.bytes.push(0x00);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits_in_acc > 0 {
            let pad_bits = 8 - self.bits_in_acc;
            let padded = (self.acc << pad_bits) | ((1_u8 << pad_bits) - 1);
            self.push_byte_stuffed(padded);
        }
        self.bytes
    }
}

fn push_dht_two_symbol_table(out: &mut Vec<u8>, table_class_and_id: u8) {
    // 2 个 2-bit 码字 (00 -> sym0=0x00, 01 -> sym1=0x01)，避免全 1 码字并完整覆盖 DC=0 与 AC=EOB
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x15, table_class_and_id]);
    out.extend_from_slice(&[
        0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00,
    ]);
    out.extend_from_slice(&[0x00, 0x01]);
}

fn make_valid_baseline_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(200);
    // SOI
    out.extend_from_slice(&[0xff, 0xd8]);
    // APP0 JFIF 1.01
    out.extend_from_slice(&[0xff, 0xe0, 0x00, 0x10]);
    out.extend_from_slice(b"JFIF\0");
    out.extend_from_slice(&[0x01, 0x01, 0x00, 0x00, 0x01]);
    out.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    // DQT (table 0, 8-bit precision, 64 字节量化表)
    out.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
    out.extend_from_slice(&[1_u8; 64]);
    // SOF0 (Baseline DCT, 8-bit precision, height, width, 1 component Y)
    out.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 0x08]);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
    // DHT DC table 0 (0x00) + AC table 0 (0x10)
    push_dht_two_symbol_table(&mut out, 0x00);
    push_dht_two_symbol_table(&mut out, 0x10);
    // SOS (1 component, Td=0 Ta=0, Ss=0, Se=63, Ah=0, Al=0)
    out.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01]);
    out.extend_from_slice(&[0x00, 0x00, 0x3f, 0x00]);

    let mcus_x = usize::from(width.div_ceil(8));
    let mcus_y = usize::from(height.div_ceil(8));
    let mcu_count = mcus_x * mcus_y;
    let mut writer = JpegBitWriter::new((mcu_count / 2) + 4);
    for _ in 0..mcu_count {
        // DC category 0 (code 0b00, 2 bits) + AC EOB (code 0b00, 2 bits)
        writer.write_bits(0b00, 2);
        writer.write_bits(0b00, 2);
    }
    out.extend_from_slice(&writer.finish());
    // EOI
    out.extend_from_slice(&[0xff, 0xd9]);
    out
}

struct LsbBitWriter {
    bytes: Vec<u8>,
    acc: u8,
    bits_in_acc: u8,
}

impl LsbBitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            acc: 0,
            bits_in_acc: 0,
        }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for bit_idx in 0..count {
            let bit = ((value >> bit_idx) & 1) as u8;
            self.acc |= bit << self.bits_in_acc;
            self.bits_in_acc += 1;
            if self.bits_in_acc == 8 {
                self.bytes.push(self.acc);
                self.acc = 0;
                self.bits_in_acc = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits_in_acc > 0 {
            self.bytes.push(self.acc);
        }
        self.bytes
    }
}

fn make_valid_vp8l_webp(width: u32, height: u32, g0: u8) -> Vec<u8> {
    assert!(width > 0 && height > 0, "WebP dimensions must be positive");
    let w_minus_1 = width - 1;
    let h_minus_1 = height - 1;

    let mut vp8x = Vec::with_capacity(10);
    vp8x.extend_from_slice(&[0x10, 0x00, 0x00, 0x00]); // alpha flag
    vp8x.extend_from_slice(&[
        (w_minus_1 & 0xff) as u8,
        ((w_minus_1 >> 8) & 0xff) as u8,
        ((w_minus_1 >> 16) & 0xff) as u8,
    ]);
    vp8x.extend_from_slice(&[
        (h_minus_1 & 0xff) as u8,
        ((h_minus_1 >> 8) & 0xff) as u8,
        ((h_minus_1 >> 16) & 0xff) as u8,
    ]);

    let vp8l_header_bits = (w_minus_1 & 0x3fff) | ((h_minus_1 & 0x3fff) << 14) | (1_u32 << 28);
    let mut vp8l = Vec::with_capacity(32 + ((width * height) as usize) / 8);
    vp8l.push(0x2f);
    vp8l.extend_from_slice(&vp8l_header_bits.to_le_bytes());

    let mut bits = LsbBitWriter::new(16 + ((width * height) as usize) / 8);
    // transform_present = 0, color_cache_present = 0, meta_prefix_codes = 0
    bits.write_bits(0, 1);
    bits.write_bits(0, 1);
    bits.write_bits(0, 1);

    // 1. Green prefix code: simple 2-symbol code (sym0 = g0, sym1 = g0 ^ 0x11)
    let g1 = g0 ^ 0x11;
    bits.write_bits(1, 1); // is_simple = 1
    bits.write_bits(1, 1); // num_symbols - 1 = 1 (2 symbols)
    bits.write_bits(1, 1); // is_first_8bits = 1
    bits.write_bits(u32::from(g0), 8);
    bits.write_bits(u32::from(g1), 8);

    // 2. Red prefix code: simple 1-symbol code (0x40)
    bits.write_bits(1, 1);
    bits.write_bits(0, 1);
    bits.write_bits(1, 1);
    bits.write_bits(0x40, 8);

    // 3. Blue prefix code: simple 1-symbol code (0xc0)
    bits.write_bits(1, 1);
    bits.write_bits(0, 1);
    bits.write_bits(1, 1);
    bits.write_bits(0xc0, 8);

    // 4. Alpha prefix code: simple 1-symbol code (0xff)
    bits.write_bits(1, 1);
    bits.write_bits(0, 1);
    bits.write_bits(1, 1);
    bits.write_bits(0xff, 8);

    // 5. Distance prefix code: simple 1-symbol code (symbol 0, 1-bit encoding)
    bits.write_bits(1, 1);
    bits.write_bits(0, 1);
    bits.write_bits(0, 1);
    bits.write_bits(0, 1);

    // 像素流：每个像素仅写入 1 bit Green 索引（Red/Blue/Alpha 单符号前缀码不消耗比特）
    for y in 0..height {
        for x in 0..width {
            bits.write_bits((x ^ y) & 1, 1);
        }
    }
    vp8l.extend_from_slice(&bits.finish());

    let vp8l_unpadded_len = u32::try_from(vp8l.len()).expect("vp8l fits u32");
    let vp8l_needs_pad = !vp8l.len().is_multiple_of(2);
    let vp8l_padded_len = vp8l_unpadded_len + u32::from(vp8l_needs_pad);

    let riff_size = 4_u32 + (8 + vp8x.len() as u32) + (8 + vp8l_padded_len);
    let mut out = Vec::with_capacity(8 + riff_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8X");
    out.extend_from_slice(&(vp8x.len() as u32).to_le_bytes());
    out.extend_from_slice(&vp8x);
    out.extend_from_slice(b"VP8L");
    out.extend_from_slice(&vp8l_unpadded_len.to_le_bytes());
    out.extend_from_slice(&vp8l);
    if vp8l_needs_pad {
        out.push(0x00);
    }
    out
}

fn make_valid_svg(width: u32, height: u32, tag: &str, extra_elements: &str) -> String {
    let head = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" data-tag=\"{tag}\">"
    );
    format!("{head}{extra_elements}</svg>\n")
}

fn make_valid_gif(width: u16, height: u16, rgb0: [u8; 3], rgb1: [u8; 3]) -> Vec<u8> {
    assert!(width > 0 && height > 0, "GIF dimensions must be positive");
    let mut out = Vec::with_capacity(64 + usize::from(width) * usize::from(height));
    out.extend_from_slice(b"GIF89a");
    // Logical Screen Descriptor: width, height, GCT=1 (2 colors), bg=0, aspect=0
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&[0x80, 0x00, 0x00]);
    // Global Color Table (2 entries)
    out.extend_from_slice(&rgb0);
    out.extend_from_slice(&rgb1);
    // Image Descriptor
    out.push(0x2c);
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(0x00);

    // LZW Image Data (min_code_size = 2, Clear = 4, EOI = 5)
    // 每输出 2 个像素即发送 Clear，确保码表永不溢出 3-bit 宽度且对任意尺寸 100% 合法可解
    out.push(0x02);
    let mut bits = LsbBitWriter::new(usize::from(width) * usize::from(height) + 8);
    bits.write_bits(4, 3); // Clear
    let mut since_clear = 0_u8;
    for y in 0..height {
        for x in 0..width {
            let color_idx = u32::from((x ^ y) & 1);
            bits.write_bits(color_idx, 3);
            since_clear += 1;
            if since_clear == 2 {
                bits.write_bits(4, 3); // Clear 保持码表 <= 7，码宽恒为 3 bit
                since_clear = 0;
            }
        }
    }
    bits.write_bits(5, 3); // EOI
    let lzw_bytes = bits.finish();
    for chunk in lzw_bytes.chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0x00); // Block Terminator
    out.push(0x3b); // GIF Trailer
    out
}

fn make_valid_ico(entries: &[(u8, u8, [u8; 4])]) -> Vec<u8> {
    assert!(!entries.is_empty(), "ICO must contain at least one entry");
    let count = u16::try_from(entries.len()).expect("ICO entry count fits u16");
    let header_and_dir_len = 6_u32 + 16_u32 * u32::from(count);
    let payloads: Vec<Vec<u8>> = entries
        .iter()
        .map(|&(w, h, rgba)| make_minimal_png(u32::from(w), u32::from(h), rgba))
        .collect();
    let total_payload: usize = payloads.iter().map(Vec::len).sum();

    let mut out = Vec::with_capacity(header_and_dir_len as usize + total_payload);
    // ICONDIR: reserved=0, type=1 (icon), count
    out.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = header_and_dir_len;
    for (&(w, h, _), payload) in entries.iter().zip(payloads.iter()) {
        let len_u32 = u32::try_from(payload.len()).expect("ICO entry PNG fits u32");
        out.extend_from_slice(&[w, h, 0, 0, 1, 0, 32, 0]);
        out.extend_from_slice(&len_u32.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += len_u32;
    }

    for payload in payloads {
        out.extend_from_slice(&payload);
    }
    out
}
