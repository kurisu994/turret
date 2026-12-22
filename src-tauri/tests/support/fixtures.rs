//! 确定性 Git 测试仓库夹具与 PRNG 生成器（纯 std + platform 抽象，无平台条件编译分支）

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use turret_lib::platform::{
    build_git_command_spec, build_std_command_os, current_platform, default_git_program,
    normalize_os_path, path_buf_from_raw_bytes, set_executable_permissions, AuthMode,
    ExclusiveTempDir, OsCommandSpec, PathResolutionMode,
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

    /// 返回当前夹具仓库显式隔离的本地 Hooks 目录路径（位于夹具根目录内）
    pub fn isolated_hooks_path(&self) -> PathBuf {
        self.main_repo_dir.join(".git").join("hooks")
    }

    /// 返回当前夹具的确定性提交时间戳（秒）
    pub fn current_commit_timestamp(&self) -> u64 {
        BASE_COMMIT_TIMESTAMP + self.commit_step.load(Ordering::Relaxed)
    }

    /// 校验临时仓库本地 `.git/config` 已完整隔离签名、Hooks、身份与缓存选项，避免宿主全局配置泄漏
    pub fn verify_isolated_local_config(&self) -> Result<(), String> {
        let read_local = |key: &str| -> Result<String, String> {
            let output = self
                .git_command(&["config", "--local", "--get", key])
                .output()
                .map_err(|err| format!("failed reading local git config {key}: {err}"))?;
            if !output.status.success() {
                return Err(format!(
                    "missing required local git config key '{key}': {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        };

        let expected_pairs = [
            ("user.name", "Turret Fixture"),
            ("user.email", "fixture@turret.local"),
            ("user.useConfigOnly", "false"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.fsmonitor", "false"),
            ("core.untrackedCache", "false"),
        ];
        for (key, expected) in expected_pairs {
            let actual = read_local(key)?;
            if actual != expected {
                return Err(format!(
                    "local git config '{key}' mismatch: expected '{expected}', got '{actual}'"
                ));
            }
        }

        let hooks_val = read_local("core.hooksPath")?;
        let canonical_root = fs::canonicalize(&self.root_dir)
            .map_err(|err| format!("canonicalize fixture root_dir failed: {err}"))?;
        let canonical_hooks = fs::canonicalize(Path::new(&hooks_val))
            .map_err(|err| format!("canonicalize core.hooksPath '{hooks_val}' failed: {err}"))?;
        let expected_hooks = fs::canonicalize(self.isolated_hooks_path())
            .map_err(|err| format!("canonicalize expected hooks dir failed: {err}"))?;
        if !canonical_hooks.starts_with(&canonical_root) || canonical_hooks != expected_hooks {
            return Err(format!(
                "core.hooksPath '{}' does not match isolated fixture hooks dir '{}'",
                canonical_hooks.display(),
                expected_hooks.display()
            ));
        }

        Ok(())
    }

    /// 构造受控隔离环境下的 Git 命令（注入空全局/系统配置与固定身份环境变量），校验失败时 panic
    pub fn git_command(&self, args: &[&str]) -> Command {
        self.try_git_command(args)
            .unwrap_or_else(|err| panic!("{err}"))
    }

    /// 尝试构造受控隔离环境下的 Git 命令（严格校验仓界与子命令参数，违规返回 `Err`）
    pub fn try_git_command(&self, args: &[&str]) -> Result<Command, String> {
        self.try_git_command_in(&self.active_dir, args)
    }

    /// 在指定工作目录下构造受控隔离环境下的 Git 命令，校验失败时 panic
    pub fn git_command_in(&self, dir: &Path, args: &[&str]) -> Command {
        self.try_git_command_in(dir, args)
            .unwrap_or_else(|err| panic!("{err}"))
    }

    /// 尝试在指定工作目录下构造受控隔离环境下的 Git 命令（强制校验规范化仓库边界、顶层选项与子命令参数）
    pub fn try_git_command_in(&self, dir: &Path, args: &[&str]) -> Result<Command, String> {
        let os_args: Vec<&OsStr> = args.iter().map(|s| OsStr::new(*s)).collect();
        let canonical_root = fs::canonicalize(&self.root_dir).map_err(|err| {
            format!(
                "failed to canonicalize fixture root_dir {}: {err}",
                self.root_dir.display()
            )
        })?;
        let canonical_dir = fs::canonicalize(dir).map_err(|err| {
            format!(
                "failed to canonicalize fixture git cwd {}: {err}",
                dir.display()
            )
        })?;
        if !canonical_dir.starts_with(&canonical_root) {
            return Err(format!(
                "git cwd {} escaped fixture root {}",
                canonical_dir.display(),
                canonical_root.display()
            ));
        }

        let parsed = validate_git_args_within_root(&canonical_root, &canonical_dir, &os_args)?;
        let explicit_gd_clean = parsed
            .resolved_explicit_git_dir
            .as_deref()
            .map(strip_windows_verbatim_prefix);
        let explicit_wt_clean = parsed
            .resolved_explicit_work_tree
            .as_deref()
            .map(strip_windows_verbatim_prefix);

        match parsed.subcommand {
            Some(b"init" | b"init-db") => {
                let init_target_dir = parsed
                    .init_target_dir
                    .as_deref()
                    .unwrap_or(&parsed.effective_cwd);
                self.verify_init_target_within_root(
                    &canonical_root,
                    init_target_dir,
                    parsed.resolved_explicit_git_dir.as_deref(),
                    parsed.resolved_explicit_work_tree.as_deref(),
                    parsed.init_separate_git_dir.as_deref(),
                )?;
            }
            Some(b"clone") => {
                if parsed
                    .resolved_explicit_git_dir
                    .as_deref()
                    .is_some_and(|gd| fs::symlink_metadata(gd).is_ok())
                {
                    self.verify_rev_parse_within_root(
                        &canonical_root,
                        &parsed.effective_cwd,
                        explicit_gd_clean.as_deref(),
                        explicit_wt_clean.as_deref(),
                    )?;
                }
            }
            _ => {
                self.verify_rev_parse_within_root(
                    &canonical_root,
                    &parsed.effective_cwd,
                    explicit_gd_clean.as_deref(),
                    explicit_wt_clean.as_deref(),
                )?;
            }
        }

        Ok(self.build_raw_git_command_in(dir, &os_args))
    }

    fn build_raw_git_command_in(&self, dir: &Path, args: &[&OsStr]) -> Command {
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
        let hooks_dir = dir.join(".git").join("hooks");
        fs::create_dir_all(&hooks_dir).expect("create isolated fixture hooks dir");
        let canonical_hooks =
            fs::canonicalize(&hooks_dir).expect("canonicalize isolated fixture hooks dir");
        let raw_hooks_str = strip_windows_verbatim_prefix(&canonical_hooks)
            .to_string_lossy()
            .into_owned();
        let hooks_git_path = normalize_os_path(&raw_hooks_str, current_platform()).git_path;

        // 显式写入仓库局部隔离配置，确保生产 Git 提交路径（不继承 FixtureRepo 环境变量）
        // 也不会受到宿主全局 GPG 签名、全局 core.hooksPath、身份或 fsmonitor 配置干扰
        self.run_git_in_ok(dir, &["config", "--local", "user.name", "Turret Fixture"]);
        self.run_git_in_ok(
            dir,
            &["config", "--local", "user.email", "fixture@turret.local"],
        );
        self.run_git_in_ok(dir, &["config", "--local", "user.useConfigOnly", "false"]);
        self.run_git_in_ok(dir, &["config", "--local", "commit.gpgsign", "false"]);
        self.run_git_in_ok(dir, &["config", "--local", "tag.gpgsign", "false"]);
        self.run_git_in_ok(
            dir,
            &["config", "--local", "core.hooksPath", &hooks_git_path],
        );
        self.run_git_in_ok(dir, &["config", "--local", "core.autocrlf", "false"]);
        self.run_git_in_ok(dir, &["config", "--local", "core.fsmonitor", "false"]);
        self.run_git_in_ok(dir, &["config", "--local", "core.untrackedCache", "false"]);
    }

    fn write_repo_file(&self, rel_path: &str, bytes: &[u8]) {
        self.try_write_repo_file(rel_path, bytes)
            .unwrap_or_else(|err| panic!("{err}"));
    }

    /// 尝试向主夹具仓库写入相对路径文件（逐层校验目录与末级路径，拒绝任意符号链接）
    pub fn try_write_repo_file(&self, rel_path: &str, bytes: &[u8]) -> Result<(), String> {
        if rel_path.is_empty() {
            return Err("write_repo_file path cannot be empty".to_string());
        }
        let rel = Path::new(rel_path);
        if rel.is_absolute() {
            return Err(format!(
                "write_repo_file requires relative path, got {rel_path}"
            ));
        }

        let mut segments: Vec<&OsStr> = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => segments.push(seg),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(format!(
                        "write_repo_file refuses invalid path component in {rel_path}"
                    ));
                }
            }
        }
        if segments.is_empty() {
            return Err(format!(
                "write_repo_file requires a file path, got {rel_path}"
            ));
        }

        let canonical_root = fs::canonicalize(&self.root_dir).map_err(|err| {
            format!(
                "failed to canonicalize root_dir {}: {err}",
                self.root_dir.display()
            )
        })?;
        let canonical_main = fs::canonicalize(&self.main_repo_dir).map_err(|err| {
            format!(
                "failed to canonicalize main_repo_dir {}: {err}",
                self.main_repo_dir.display()
            )
        })?;
        if !canonical_main.starts_with(&canonical_root) {
            return Err(format!(
                "main_repo_dir {} escaped root_dir {}",
                canonical_main.display(),
                canonical_root.display()
            ));
        }

        let mut cur = canonical_main.clone();
        for &seg in &segments[..segments.len() - 1] {
            cur.push(seg);
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(format!(
                            "write_repo_file refuses symlink directory {}",
                            cur.display()
                        ));
                    }
                    if !meta.is_dir() {
                        return Err(format!(
                            "write_repo_file expected directory at {}",
                            cur.display()
                        ));
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    fs::create_dir(&cur).map_err(|create_err| {
                        format!("create directory {}: {create_err}", cur.display())
                    })?;
                }
                Err(err) => {
                    return Err(format!("inspect directory {}: {err}", cur.display()));
                }
            }
        }

        let canonical_parent = fs::canonicalize(&cur)
            .map_err(|err| format!("canonicalize parent directory {}: {err}", cur.display()))?;
        if !canonical_parent.starts_with(&canonical_main) {
            return Err(format!(
                "write_repo_file parent {} escaped repo {}",
                canonical_parent.display(),
                canonical_main.display()
            ));
        }

        let target = cur.join(segments[segments.len() - 1]);
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "write_repo_file refuses leaf symlink {}",
                        target.display()
                    ));
                }
                if !meta.is_file() {
                    return Err(format!(
                        "write_repo_file target {} is not a regular file",
                        target.display()
                    ));
                }
                let canonical_target = fs::canonicalize(&target)
                    .map_err(|err| format!("canonicalize target {}: {err}", target.display()))?;
                if !canonical_target.starts_with(&canonical_main) {
                    return Err(format!(
                        "write_repo_file target {} escaped repo {}",
                        canonical_target.display(),
                        canonical_main.display()
                    ));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!("inspect target {}: {err}", target.display()));
            }
        }

        fs::write(&target, bytes)
            .map_err(|err| format!("write fixture file {}: {err}", target.display()))
    }

    /// 在夹具根目录边界内（通过 `GIT_CEILING_DIRECTORIES` 阻断穿透宿主仓）探测目标目录是否解析出已有仓库
    fn probe_existing_repo_within_ceiling(
        &self,
        canonical_root: &Path,
        probe_dir: &Path,
        explicit_git_dir: Option<&OsStr>,
        explicit_work_tree: Option<&OsStr>,
    ) -> Result<bool, String> {
        let mut query_args: Vec<OsString> = vec![OsString::from("--no-optional-locks")];
        if let Some(gd) = explicit_git_dir {
            let mut flag = OsString::from("--git-dir=");
            flag.push(gd);
            query_args.push(flag);
        }
        if let Some(wt) = explicit_work_tree {
            let mut flag = OsString::from("--work-tree=");
            flag.push(wt);
            query_args.push(flag);
        }
        query_args.push(OsString::from("rev-parse"));
        query_args.push(OsString::from("--git-dir"));
        let query_refs: Vec<&OsStr> = query_args.iter().map(OsString::as_os_str).collect();

        let mut cmd = self.build_raw_git_command_in(probe_dir, &query_refs);
        if let Some(ceiling) = canonical_root.parent() {
            cmd.env(
                "GIT_CEILING_DIRECTORIES",
                strip_windows_verbatim_prefix(ceiling),
            );
        }
        let out = cmd.output().map_err(|err| {
            format!(
                "execute git rev-parse probe in {}: {err}",
                probe_dir.display()
            )
        })?;
        Ok(out.status.success())
    }

    /// 校验 `git init` / `git init-db` 目标目录：若目标目录或其向夹具根方向已存在 `.git`、显式指定了已存在的
    /// `--git-dir`/`--separate-git-dir`，或在夹具边界内探测出已有仓库，则强制执行完整仓界校验
    fn verify_init_target_within_root(
        &self,
        canonical_root: &Path,
        init_target_dir: &Path,
        resolved_explicit_git_dir: Option<&Path>,
        resolved_explicit_work_tree: Option<&Path>,
        resolved_separate_git_dir: Option<&Path>,
    ) -> Result<(), String> {
        let probe_dir = nearest_existing_dir_within_root(canonical_root, init_target_dir)?;
        let explicit_wt_clean = resolved_explicit_work_tree.map(strip_windows_verbatim_prefix);
        let explicit_wt_os = explicit_wt_clean.as_deref();

        // 1. 检查目标目录及向夹具根方向是否已有 `.git`（文件/目录/symlink/gitfile）或裸仓
        let has_dot_git = has_existing_dot_git_up_to_root(canonical_root, &probe_dir);
        let detected_cwd_repo = has_dot_git
            || self.probe_existing_repo_within_ceiling(canonical_root, &probe_dir, None, None)?;
        if detected_cwd_repo {
            self.verify_rev_parse_within_root(canonical_root, &probe_dir, None, None)?;
        }

        // 2. 若显式传入 `--git-dir` 且已存在（或解析为已有仓库），同样强制核验其仓界
        if let Some(gd) = resolved_explicit_git_dir {
            let gd_clean = strip_windows_verbatim_prefix(gd);
            let gd_exists = fs::symlink_metadata(gd).is_ok();
            let detected_explicit_repo = gd_exists
                || self.probe_existing_repo_within_ceiling(
                    canonical_root,
                    &probe_dir,
                    Some(gd_clean.as_os_str()),
                    explicit_wt_os,
                )?;
            if detected_explicit_repo {
                self.verify_rev_parse_within_root(
                    canonical_root,
                    &probe_dir,
                    Some(gd_clean.as_os_str()),
                    explicit_wt_os,
                )?;
            }
        }

        // 3. 若显式传入 `--separate-git-dir` 且目标已存在仓库元数据，校验其真实 common-dir 未外逃
        if let Some(sep_dir) = resolved_separate_git_dir.filter(|p| fs::symlink_metadata(p).is_ok())
        {
            let sep_clean = strip_windows_verbatim_prefix(sep_dir);
            let sep_is_repo = self.probe_existing_repo_within_ceiling(
                canonical_root,
                &probe_dir,
                Some(sep_clean.as_os_str()),
                None,
            )?;
            if sep_is_repo
                || fs::symlink_metadata(sep_dir.join("HEAD")).is_ok()
                || fs::symlink_metadata(sep_dir.join("commondir")).is_ok()
            {
                self.verify_rev_parse_within_root(
                    canonical_root,
                    &probe_dir,
                    Some(sep_clean.as_os_str()),
                    None,
                )?;
            }
        }

        Ok(())
    }

    fn verify_rev_parse_within_root(
        &self,
        canonical_root: &Path,
        effective_cwd: &Path,
        explicit_git_dir: Option<&OsStr>,
        explicit_work_tree: Option<&OsStr>,
    ) -> Result<(), String> {
        let mut base_flags: Vec<OsString> = vec![OsString::from("--no-optional-locks")];
        if let Some(gd) = explicit_git_dir {
            let mut flag = OsString::from("--git-dir=");
            flag.push(gd);
            base_flags.push(flag);
        }
        if let Some(wt) = explicit_work_tree {
            let mut flag = OsString::from("--work-tree=");
            flag.push(wt);
            base_flags.push(flag);
        }

        let mut query_args = base_flags.clone();
        query_args.push(OsString::from("rev-parse"));
        query_args.push(OsString::from("--git-dir"));
        query_args.push(OsString::from("--git-common-dir"));
        query_args.push(OsString::from("--is-inside-work-tree"));
        query_args.push(OsString::from("--is-bare-repository"));
        let query_refs: Vec<&OsStr> = query_args.iter().map(OsString::as_os_str).collect();

        let out = self
            .build_raw_git_command_in(effective_cwd, &query_refs)
            .output()
            .map_err(|err| {
                format!(
                    "execute git rev-parse in {}: {err}",
                    effective_cwd.display()
                )
            })?;
        if !out.status.success() {
            return Err(format!(
                "git rev-parse failed in {}: {}",
                effective_cwd.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }

        let lines: Vec<&[u8]> = out
            .stdout
            .split(|&b| b == b'\n')
            .map(|line| trim_ascii_whitespace_bytes(line.strip_suffix(b"\r").unwrap_or(line)))
            .filter(|line| !line.is_empty())
            .collect();
        if lines.len() != 4 {
            return Err(format!(
                "unexpected rev-parse output line count {} in {}",
                lines.len(),
                effective_cwd.display()
            ));
        }

        for (label, raw_bytes) in [("--git-dir", lines[0]), ("--git-common-dir", lines[1])] {
            verify_rev_parse_path_within_root(canonical_root, effective_cwd, label, raw_bytes)?;
        }

        let inside_work_tree = match lines[2] {
            b"true" => true,
            b"false" => false,
            other => {
                return Err(format!(
                    "unexpected --is-inside-work-tree value '{}' in {}",
                    String::from_utf8_lossy(other),
                    effective_cwd.display()
                ));
            }
        };
        let is_bare_repo = match lines[3] {
            b"true" => true,
            b"false" => false,
            other => {
                return Err(format!(
                    "unexpected --is-bare-repository value '{}' in {}",
                    String::from_utf8_lossy(other),
                    effective_cwd.display()
                ));
            }
        };

        // 非裸仓必须位于工作树内，防止外部 core.worktree 或 .git 目录内执行逃逸
        if !inside_work_tree {
            if !is_bare_repo {
                return Err(format!(
                    "git rev-parse reported --is-inside-work-tree=false for non-bare repo in {}",
                    effective_cwd.display()
                ));
            }
            return Ok(());
        }

        let mut top_args = base_flags;
        top_args.push(OsString::from("rev-parse"));
        top_args.push(OsString::from("--show-toplevel"));
        let top_refs: Vec<&OsStr> = top_args.iter().map(OsString::as_os_str).collect();
        let top_out = self
            .build_raw_git_command_in(effective_cwd, &top_refs)
            .output()
            .map_err(|err| {
                format!(
                    "execute git rev-parse --show-toplevel in {}: {err}",
                    effective_cwd.display()
                )
            })?;
        if !top_out.status.success() {
            return Err(format!(
                "git rev-parse --show-toplevel failed in {}: {}",
                effective_cwd.display(),
                String::from_utf8_lossy(&top_out.stderr).trim()
            ));
        }
        let trimmed = trim_ascii_whitespace_bytes(&top_out.stdout);
        if trimmed.is_empty() {
            return Err(format!(
                "git rev-parse --show-toplevel returned empty path in {}",
                effective_cwd.display()
            ));
        }
        verify_rev_parse_path_within_root(
            canonical_root,
            effective_cwd,
            "--show-toplevel",
            trimmed,
        )?;

        Ok(())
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

const MAX_SYMLINK_DEPTH: usize = 32;

struct ParsedGitInvocation<'a> {
    effective_cwd: PathBuf,
    resolved_explicit_git_dir: Option<PathBuf>,
    resolved_explicit_work_tree: Option<PathBuf>,
    subcommand: Option<&'a [u8]>,
    init_target_dir: Option<PathBuf>,
    init_separate_git_dir: Option<PathBuf>,
}

struct InitArgsValidation {
    target_dir: Option<PathBuf>,
    separate_git_dir: Option<PathBuf>,
}

/// 剥离 Windows 扩展长度路径前缀（`\\?\` / `\\?\UNC\`），确保传给 Git 参数与 `GIT_CEILING_DIRECTORIES` 兼容
fn strip_windows_verbatim_prefix(path: &Path) -> OsString {
    if let Some(s) = path.to_str() {
        if let Some(unc_rest) = s.strip_prefix(r"\\?\UNC\") {
            return OsString::from(format!(r"\\{unc_rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return OsString::from(rest);
        }
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    if let Some(unc_rest) = bytes.strip_prefix(br"\\?\UNC\") {
        let mut out = Vec::with_capacity(2 + unc_rest.len());
        out.extend_from_slice(br"\\");
        out.extend_from_slice(unc_rest);
        if let Ok(os) = os_string_from_raw_bytes(&out) {
            return os;
        }
    } else if let Some(os) = bytes
        .strip_prefix(br"\\?\")
        .and_then(|rest| os_string_from_raw_bytes(rest).ok())
    {
        return os;
    }
    path.as_os_str().to_os_string()
}

/// 在夹具根目录内定位 `target_path` 自身或最近的已存在祖先目录，用于安全执行 `rev-parse` 探测
fn nearest_existing_dir_within_root(
    canonical_root: &Path,
    target_path: &Path,
) -> Result<PathBuf, String> {
    let mut cur = target_path.to_path_buf();
    loop {
        if !cur.starts_with(canonical_root) {
            return Err(format!(
                "git init target {} escaped fixture root {}",
                target_path.display(),
                canonical_root.display()
            ));
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let canon = fs::canonicalize(&cur).map_err(|err| {
                        format!(
                            "failed to canonicalize git init target {}: {err}",
                            cur.display()
                        )
                    })?;
                    if !canon.starts_with(canonical_root) {
                        return Err(format!(
                            "git init target {} escaped fixture root {}",
                            canon.display(),
                            canonical_root.display()
                        ));
                    }
                    if canon.is_dir() {
                        return Ok(canon);
                    }
                } else if meta.is_dir() {
                    return Ok(cur);
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "failed to inspect git init target {}: {err}",
                    cur.display()
                ));
            }
        }
        if cur == canonical_root {
            return Err(format!(
                "fixture root {} is not an existing directory",
                canonical_root.display()
            ));
        }
        if !cur.pop() {
            return Err(format!(
                "git init target {} has no existing ancestor within fixture root {}",
                target_path.display(),
                canonical_root.display()
            ));
        }
    }
}

/// 检查从 `probe_dir` 向上至 `canonical_root`（含）路径上是否已存在 `.git`（文件、目录或符号链接）
fn has_existing_dot_git_up_to_root(canonical_root: &Path, probe_dir: &Path) -> bool {
    let mut cur = probe_dir.to_path_buf();
    while cur.starts_with(canonical_root) {
        if fs::symlink_metadata(cur.join(".git")).is_ok() {
            return true;
        }
        if cur == canonical_root || !cur.pop() {
            break;
        }
    }
    false
}

/// 解析 Git 长选项（`--opt` 或 `--opt=val`），返回 `(不含 -- 的选项名, 可选内联值)`
fn split_long_option(arg: &[u8]) -> Option<(&[u8], Option<&[u8]>)> {
    let rest = arg.strip_prefix(b"--")?;
    if rest.is_empty() {
        return None;
    }
    match rest.iter().position(|&b| b == b'=') {
        Some(pos) => {
            let name = &rest[..pos];
            if name.is_empty() {
                None
            } else {
                Some((name, Some(&rest[pos + 1..])))
            }
        }
        None => Some((rest, None)),
    }
}

/// 判断给定长选项名（不含 `--`）是否为完整选项名 `full` 的合法前缀缩写（长度不小于 `min_prefix_len`）
fn long_opt_matches_prefix(name: &[u8], full: &[u8], min_prefix_len: usize) -> bool {
    name.len() >= min_prefix_len && name.len() <= full.len() && full.starts_with(name)
}

fn verify_rev_parse_path_within_root(
    canonical_root: &Path,
    effective_cwd: &Path,
    label: &str,
    raw_bytes: &[u8],
) -> Result<(), String> {
    let raw_path = path_buf_from_raw_bytes(raw_bytes)
        .map_err(|err| format!("decode raw path bytes from git rev-parse {label}: {err}"))?;
    let resolved = if raw_path.is_relative() {
        effective_cwd.join(&raw_path)
    } else {
        raw_path
    };
    let canonical = fs::canonicalize(&resolved).map_err(|err| {
        format!(
            "failed to canonicalize {label} {}: {err}",
            resolved.display()
        )
    })?;
    if !canonical.starts_with(canonical_root) {
        return Err(format!(
            "{label} {} escaped fixture root {}",
            canonical.display(),
            canonical_root.display()
        ));
    }
    Ok(())
}

fn resolve_and_verify_path_within_root(
    canonical_root: &Path,
    base_dir: &Path,
    target: &Path,
    reject_leaf_symlink: bool,
) -> Result<PathBuf, String> {
    if target.as_os_str().is_empty() {
        return Err("empty path is not allowed".to_string());
    }
    let canonical_base = fs::canonicalize(base_dir).map_err(|err| {
        format!(
            "failed to canonicalize base directory {}: {err}",
            base_dir.display()
        )
    })?;
    if !canonical_base.starts_with(canonical_root) {
        return Err(format!(
            "base directory {} escaped root {}",
            canonical_base.display(),
            canonical_root.display()
        ));
    }
    resolve_components_with_depth(
        canonical_root,
        &canonical_base,
        target,
        reject_leaf_symlink,
        !target.is_absolute(),
        true,
        MAX_SYMLINK_DEPTH,
    )
}

fn resolve_components_with_depth(
    canonical_root: &Path,
    base_dir: &Path,
    target: &Path,
    reject_leaf_symlink: bool,
    enforce_root_immediately: bool,
    enforce_final_root: bool,
    depth_left: usize,
) -> Result<PathBuf, String> {
    if depth_left == 0 {
        return Err(format!(
            "symlink resolution depth exceeded {MAX_SYMLINK_DEPTH} at {}",
            target.display()
        ));
    }
    let is_abs = target.is_absolute();
    let mut cur = if is_abs {
        PathBuf::new()
    } else {
        base_dir.to_path_buf()
    };
    let mut entered_root = if is_abs {
        false
    } else {
        enforce_root_immediately
    };

    let comps: Vec<Component<'_>> = target.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        let is_leaf = comps[idx + 1..]
            .iter()
            .all(|next| matches!(next, Component::CurDir));
        match comp {
            Component::Prefix(p) => {
                if !is_abs {
                    return Err(format!(
                        "unexpected path prefix in relative path {}",
                        target.display()
                    ));
                }
                cur.push(p.as_os_str());
            }
            Component::RootDir => {
                if !is_abs {
                    return Err(format!(
                        "unexpected root dir in relative path {}",
                        target.display()
                    ));
                }
                cur.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !cur.pop() {
                    return Err(format!(
                        "path {} escaped filesystem root via '..'",
                        target.display()
                    ));
                }
                if entered_root && !cur.starts_with(canonical_root) {
                    return Err(format!(
                        "path {} escaped root {} via '..'",
                        target.display(),
                        canonical_root.display()
                    ));
                }
            }
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        if reject_leaf_symlink && is_leaf {
                            return Err(format!("symlink leaf {} is not allowed", cur.display()));
                        }
                        let link_target = fs::read_link(&cur).map_err(|err| {
                            format!("failed to read symlink {}: {err}", cur.display())
                        })?;
                        let link_parent = cur.parent().ok_or_else(|| {
                            format!("symlink {} has no parent directory", cur.display())
                        })?;
                        cur = resolve_components_with_depth(
                            canonical_root,
                            link_parent,
                            &link_target,
                            false,
                            entered_root,
                            entered_root,
                            depth_left - 1,
                        )?;
                        if entered_root && !cur.starts_with(canonical_root) {
                            return Err(format!(
                                "symlink target {} escaped root {}",
                                cur.display(),
                                canonical_root.display()
                            ));
                        }
                    }
                    Ok(_) => {
                        let canon = fs::canonicalize(&cur).map_err(|err| {
                            format!("failed to canonicalize {}: {err}", cur.display())
                        })?;
                        if entered_root && !canon.starts_with(canonical_root) {
                            return Err(format!(
                                "resolved path {} escaped root {}",
                                canon.display(),
                                canonical_root.display()
                            ));
                        }
                        cur = canon;
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        if entered_root && !cur.starts_with(canonical_root) {
                            return Err(format!(
                                "path {} escaped root {}",
                                cur.display(),
                                canonical_root.display()
                            ));
                        }
                    }
                    Err(err) => {
                        return Err(format!("failed to inspect path {}: {err}", cur.display()));
                    }
                }
                if !entered_root && cur.starts_with(canonical_root) {
                    entered_root = true;
                }
            }
        }
    }

    if enforce_final_root && !cur.starts_with(canonical_root) {
        return Err(format!(
            "resolved path {} escaped root {}",
            cur.display(),
            canonical_root.display()
        ));
    }
    Ok(cur)
}

fn validate_flag_path_within_root(
    canonical_root: &Path,
    effective_cwd: &Path,
    raw_path_bytes: &[u8],
    flag_name: &str,
    reject_leaf_symlink: bool,
) -> Result<PathBuf, String> {
    let raw_path = path_buf_from_raw_bytes(raw_path_bytes)
        .map_err(|err| format!("invalid path bytes in git flag {flag_name}: {err}"))?;
    resolve_and_verify_path_within_root(
        canonical_root,
        effective_cwd,
        &raw_path,
        reject_leaf_symlink,
    )
    .map_err(|err| format!("git flag {flag_name} rejected: {err}"))
}

fn os_string_from_raw_bytes(bytes: &[u8]) -> Result<OsString, String> {
    path_buf_from_raw_bytes(bytes).map(PathBuf::into_os_string)
}

enum ProtectedConfigKeyKind {
    /// 路径类受保护配置键：`-c` 必须严格校验路径落在夹具根内，`--config-env` 一律直接拒绝
    PathWithinRoot,
    /// 可执行或动态条件包含类受保护配置键：无论 `-c` 还是 `--config-env` 一律直接拒绝
    AlwaysForbidden,
}

fn classify_protected_git_config_key(key_lower: &str) -> Option<ProtectedConfigKeyKind> {
    if key_lower.starts_with("includeif.")
        || matches!(key_lower, "core.fsmonitor" | "core.sshcommand")
    {
        return Some(ProtectedConfigKeyKind::AlwaysForbidden);
    }
    if matches!(
        key_lower,
        "format.outputdirectory"
            | "core.worktree"
            | "core.gitdir"
            | "core.hookspath"
            | "init.templatedir"
            | "core.excludesfile"
            | "core.attributesfile"
            | "include.path"
    ) {
        return Some(ProtectedConfigKeyKind::PathWithinRoot);
    }
    None
}

fn validate_config_path_value(
    canonical_root: &Path,
    effective_cwd: &Path,
    val_bytes: &[u8],
    key_lower: &str,
    reject_leaf_symlink: bool,
) -> Result<(), String> {
    if val_bytes.starts_with(b"~") {
        return Err(format!("git config {key_lower} tilde path is not allowed"));
    }
    if val_bytes.starts_with(b"%(") {
        return Err(format!(
            "git config {key_lower} runtime path interpolation is not allowed"
        ));
    }
    validate_flag_path_within_root(
        canonical_root,
        effective_cwd,
        val_bytes,
        &format!("config {key_lower}"),
        reject_leaf_symlink,
    )?;
    Ok(())
}

fn validate_config_override(
    canonical_root: &Path,
    effective_cwd: &Path,
    raw_bytes: &[u8],
    is_env: bool,
) -> Result<(), String> {
    let (key_bytes, val_opt) = match raw_bytes.iter().position(|&b| b == b'=') {
        Some(pos) => (&raw_bytes[..pos], Some(&raw_bytes[pos + 1..])),
        None => (raw_bytes, None),
    };
    let key_str = std::str::from_utf8(key_bytes)
        .map_err(|_| "git config key is not valid UTF-8".to_string())?;
    let key_lower = key_str.trim().to_ascii_lowercase();
    let Some(kind) = classify_protected_git_config_key(&key_lower) else {
        return Ok(());
    };
    if is_env {
        return Err(format!(
            "git --config-env is forbidden for protected config key '{key_lower}'"
        ));
    }
    match kind {
        ProtectedConfigKeyKind::AlwaysForbidden => {
            return Err(format!(
                "git -c is forbidden for protected config key '{key_lower}'"
            ));
        }
        ProtectedConfigKeyKind::PathWithinRoot => {
            let Some(val_bytes) = val_opt else {
                return Err(format!(
                    "protected git config key '{key_lower}' requires '=' value"
                ));
            };
            if !val_bytes.is_empty() {
                let reject_leaf_symlink = key_lower == "format.outputdirectory";
                validate_config_path_value(
                    canonical_root,
                    effective_cwd,
                    val_bytes,
                    &key_lower,
                    reject_leaf_symlink,
                )?;
            }
        }
    }
    Ok(())
}

fn validate_git_args_within_root<'a>(
    canonical_root: &Path,
    dir: &Path,
    args: &[&'a OsStr],
) -> Result<ParsedGitInvocation<'a>, String> {
    let mut effective_cwd = dir.to_path_buf();
    let mut explicit_git_dirs: Vec<OsString> = Vec::new();
    let mut explicit_work_trees: Vec<OsString> = Vec::new();
    let mut explicit_exec_paths: Vec<OsString> = Vec::new();
    let mut deferred_configs: Vec<(OsString, bool)> = Vec::new();
    let mut subcommand: Option<&'a [u8]> = None;
    let mut subcommand_args_start = args.len();

    let mut i = 0usize;
    while i < args.len() {
        let bytes = args[i].as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        if bytes == b"-C" {
            let next = args
                .get(i + 1)
                .ok_or_else(|| "git -C flag requires path argument".to_string())?;
            effective_cwd = validate_flag_path_within_root(
                canonical_root,
                &effective_cwd,
                next.as_encoded_bytes(),
                "-C",
                false,
            )?;
            i += 2;
            continue;
        }
        if let Some(val) = bytes.strip_prefix(b"-C").filter(|v| !v.is_empty()) {
            effective_cwd = validate_flag_path_within_root(
                canonical_root,
                &effective_cwd,
                val,
                "-C<dir>",
                false,
            )?;
            i += 1;
            continue;
        }
        if bytes == b"-c" {
            let next = args
                .get(i + 1)
                .ok_or_else(|| "git -c flag requires key=value argument".to_string())?;
            deferred_configs.push(((*next).to_os_string(), false));
            i += 2;
            continue;
        }
        if let Some(val) = bytes.strip_prefix(b"-c").filter(|v| !v.is_empty()) {
            deferred_configs.push((os_string_from_raw_bytes(val)?, false));
            i += 1;
            continue;
        }
        if let Some((name, val_opt)) = split_long_option(bytes) {
            // 按 Git 顶层唯一前缀匹配 --git-dir / --work-tree / --config-env，避免误杀 --bare / --no-pager / --version
            if long_opt_matches_prefix(name, b"git-dir", 2) {
                match val_opt {
                    Some(val) => {
                        explicit_git_dirs.push(os_string_from_raw_bytes(val)?);
                        i += 1;
                    }
                    None => {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git --git-dir flag requires path argument".to_string()
                        })?;
                        explicit_git_dirs.push((*next).to_os_string());
                        i += 2;
                    }
                }
                continue;
            }
            if long_opt_matches_prefix(name, b"work-tree", 2) {
                match val_opt {
                    Some(val) => {
                        explicit_work_trees.push(os_string_from_raw_bytes(val)?);
                        i += 1;
                    }
                    None => {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git --work-tree flag requires path argument".to_string()
                        })?;
                        explicit_work_trees.push((*next).to_os_string());
                        i += 2;
                    }
                }
                continue;
            }
            if long_opt_matches_prefix(name, b"config-env", 2) {
                match val_opt {
                    Some(val) => {
                        deferred_configs.push((os_string_from_raw_bytes(val)?, true));
                        i += 1;
                    }
                    None => {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git --config-env flag requires name=var argument".to_string()
                        })?;
                        deferred_configs.push(((*next).to_os_string(), true));
                        i += 2;
                    }
                }
                continue;
            }
            if long_opt_matches_prefix(name, b"exec-path", 2) {
                if let Some(val) = val_opt.filter(|v| !v.is_empty()) {
                    explicit_exec_paths.push(os_string_from_raw_bytes(val)?);
                }
                i += 1;
                continue;
            }
            if long_opt_matches_prefix(name, b"list-cmds", 4) {
                if val_opt.is_none() {
                    return Err(
                        "git --list-cmds requires inline '=...' groups argument".to_string()
                    );
                }
                i += 1;
                continue;
            }
            if long_opt_matches_prefix(name, b"namespace", 2)
                || long_opt_matches_prefix(name, b"super-prefix", 2)
                || long_opt_matches_prefix(name, b"attr-source", 2)
            {
                if val_opt.is_some() {
                    i += 1;
                } else if args.get(i + 1).is_some() {
                    i += 2;
                } else {
                    return Err(format!(
                        "git top-level option '--{}' requires a value argument",
                        String::from_utf8_lossy(name)
                    ));
                }
                continue;
            }
            // 明确顶层布尔选项白名单，禁止未识别长选项（如 --shallow-file）通过 i += 1 静默跳过
            const SAFE_TOP_LEVEL_BOOL_LONG_OPTS: &[&[u8]] = &[
                b"bare",
                b"paginate",
                b"no-pager",
                b"no-replace-objects",
                b"no-lazy-fetch",
                b"no-optional-locks",
                b"no-advice",
                b"literal-pathspecs",
                b"glob-pathspecs",
                b"noglob-pathspecs",
                b"icase-pathspecs",
                b"version",
                b"help",
                b"html-path",
                b"man-path",
                b"info-path",
            ];
            if SAFE_TOP_LEVEL_BOOL_LONG_OPTS.contains(&name) {
                if val_opt.is_some() {
                    return Err(format!(
                        "git top-level boolean option '--{}' does not accept '=' value",
                        String::from_utf8_lossy(name)
                    ));
                }
                i += 1;
                continue;
            }
            return Err(format!(
                "unsupported git top-level long option '--{}' is rejected in fixture repo",
                String::from_utf8_lossy(name)
            ));
        }
        if matches!(bytes, b"-p" | b"-P" | b"-v" | b"-h") {
            i += 1;
            continue;
        }
        if bytes.starts_with(b"-") {
            return Err(format!(
                "unsupported git top-level short option '{}' is rejected in fixture repo",
                String::from_utf8_lossy(bytes)
            ));
        }
        subcommand = Some(bytes);
        subcommand_args_start = i + 1;
        break;
    }

    let mut resolved_explicit_git_dir: Option<PathBuf> = None;
    for gd in &explicit_git_dirs {
        let resolved = validate_flag_path_within_root(
            canonical_root,
            &effective_cwd,
            gd.as_encoded_bytes(),
            "--git-dir",
            false,
        )?;
        resolved_explicit_git_dir = Some(resolved);
    }
    let mut resolved_explicit_work_tree: Option<PathBuf> = None;
    for wt in &explicit_work_trees {
        let resolved = validate_flag_path_within_root(
            canonical_root,
            &effective_cwd,
            wt.as_encoded_bytes(),
            "--work-tree",
            false,
        )?;
        resolved_explicit_work_tree = Some(resolved);
    }
    for ep in &explicit_exec_paths {
        validate_flag_path_within_root(
            canonical_root,
            &effective_cwd,
            ep.as_encoded_bytes(),
            "--exec-path",
            false,
        )?;
    }
    for (kv, is_env) in &deferred_configs {
        validate_config_override(
            canonical_root,
            &effective_cwd,
            kv.as_encoded_bytes(),
            *is_env,
        )?;
    }

    let mut init_target_dir: Option<PathBuf> = None;
    let mut init_separate_git_dir: Option<PathBuf> = None;
    if let Some(subcmd) = subcommand {
        let init_info = validate_subcommand_args_within_root(
            canonical_root,
            &effective_cwd,
            subcmd,
            &args[subcommand_args_start..],
        )?;
        if let Some(info) = init_info {
            init_target_dir = info.target_dir;
            init_separate_git_dir = info.separate_git_dir;
        }
    }

    Ok(ParsedGitInvocation {
        effective_cwd,
        resolved_explicit_git_dir,
        resolved_explicit_work_tree,
        subcommand,
        init_target_dir,
        init_separate_git_dir,
    })
}

fn validate_subcommand_args_within_root(
    canonical_root: &Path,
    effective_cwd: &Path,
    subcommand: &[u8],
    args: &[&OsStr],
) -> Result<Option<InitArgsValidation>, String> {
    match subcommand {
        b"init" | b"init-db" => validate_init_args(canonical_root, effective_cwd, args).map(Some),
        b"config" => {
            validate_config_args(canonical_root, effective_cwd, args)?;
            Ok(None)
        }
        b"clone" => {
            validate_clone_args(canonical_root, effective_cwd, args)?;
            Ok(None)
        }
        b"worktree" => {
            validate_worktree_args(canonical_root, effective_cwd, args)?;
            Ok(None)
        }
        b"archive" => {
            validate_archive_args(canonical_root, effective_cwd, args)?;
            Ok(None)
        }
        b"bundle" => {
            validate_bundle_args(canonical_root, effective_cwd, args)?;
            Ok(None)
        }
        b"format-patch" => {
            validate_format_patch_args(canonical_root, effective_cwd, args)?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn validate_init_args(
    canonical_root: &Path,
    effective_cwd: &Path,
    args: &[&OsStr],
) -> Result<InitArgsValidation, String> {
    let mut i = 0usize;
    let mut target_dir: Option<PathBuf> = None;
    let mut separate_git_dir: Option<PathBuf> = None;
    let mut after_double_dash = false;
    while i < args.len() {
        let bytes = args[i].as_encoded_bytes();
        if !after_double_dash {
            if bytes == b"--" {
                after_double_dash = true;
                i += 1;
                continue;
            }
            if let Some((name, val_opt)) = split_long_option(bytes) {
                if long_opt_matches_prefix(name, b"template", 1) {
                    match val_opt {
                        Some(val) => {
                            if !val.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    val,
                                    "init --template=",
                                    false,
                                )?;
                            }
                            i += 1;
                        }
                        None => {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git init --template requires a path argument".to_string()
                            })?;
                            let next_bytes = next.as_encoded_bytes();
                            if !next_bytes.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next_bytes,
                                    "init --template",
                                    false,
                                )?;
                            }
                            i += 2;
                        }
                    }
                    continue;
                }
                if long_opt_matches_prefix(name, b"separate-git-dir", 2) {
                    let resolved = match val_opt {
                        Some(val) => {
                            i += 1;
                            validate_flag_path_within_root(
                                canonical_root,
                                effective_cwd,
                                val,
                                "init --separate-git-dir=",
                                true,
                            )?
                        }
                        None => {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git init --separate-git-dir requires a path argument".to_string()
                            })?;
                            i += 2;
                            validate_flag_path_within_root(
                                canonical_root,
                                effective_cwd,
                                next.as_encoded_bytes(),
                                "init --separate-git-dir",
                                true,
                            )?
                        }
                    };
                    separate_git_dir = Some(resolved);
                    continue;
                }
                if long_opt_matches_prefix(name, b"initial-branch", 2)
                    || long_opt_matches_prefix(name, b"ref-format", 2)
                    || long_opt_matches_prefix(name, b"object-format", 2)
                {
                    if val_opt.is_some() {
                        i += 1;
                    } else if args.get(i + 1).is_some() {
                        i += 2;
                    } else {
                        return Err(format!(
                            "git init '--{}' requires a value argument",
                            String::from_utf8_lossy(name)
                        ));
                    }
                    continue;
                }
                if long_opt_matches_prefix(name, b"shared", 2) {
                    // --shared 仅支持内联 --shared=<perm>，不消费后续位置参数
                    i += 1;
                    continue;
                }
                if long_opt_matches_prefix(name, b"bare", 2)
                    || long_opt_matches_prefix(name, b"quiet", 2)
                    || matches!(name, b"no-bare" | b"no-quiet")
                {
                    if val_opt.is_some() {
                        return Err(format!(
                            "git init boolean option '--{}' does not accept '=' value",
                            String::from_utf8_lossy(name)
                        ));
                    }
                    i += 1;
                    continue;
                }
                return Err(format!(
                    "git init long option '--{}' is not allowed in fixture repo",
                    String::from_utf8_lossy(name)
                ));
            }
            if bytes == b"-b" {
                if args.get(i + 1).is_none() {
                    return Err("git init -b requires a branch name argument".to_string());
                }
                i += 2;
                continue;
            }
            if bytes.starts_with(b"-b") && bytes.len() > 2 {
                i += 1;
                continue;
            }
            if matches!(bytes, b"-q" | b"-h") {
                i += 1;
                continue;
            }
            if bytes.starts_with(b"-") && bytes.len() > 1 {
                return Err(format!(
                    "git init short option '{}' is not allowed in fixture repo",
                    String::from_utf8_lossy(bytes)
                ));
            }
        }
        let resolved = validate_flag_path_within_root(
            canonical_root,
            effective_cwd,
            bytes,
            "init [directory]",
            false,
        )?;
        if target_dir.is_none() {
            target_dir = Some(resolved);
        }
        i += 1;
    }
    Ok(InitArgsValidation {
        target_dir,
        separate_git_dir,
    })
}

fn validate_config_args(
    canonical_root: &Path,
    effective_cwd: &Path,
    args: &[&OsStr],
) -> Result<(), String> {
    let mut i = 0usize;
    while i < args.len() {
        let bytes = args[i].as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        if let Some((name, val_opt)) = split_long_option(bytes) {
            if long_opt_matches_prefix(name, b"global", 2) {
                return Err("git config --global is forbidden in fixture repo".to_string());
            }
            if long_opt_matches_prefix(name, b"system", 2) {
                return Err("git config --system is forbidden in fixture repo".to_string());
            }
            if long_opt_matches_prefix(name, b"worktree", 2) {
                return Err("git config --worktree is forbidden in fixture repo".to_string());
            }
            if long_opt_matches_prefix(name, b"file", 2) {
                match val_opt {
                    Some(val) => {
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            val,
                            "config --file=",
                            true,
                        )?;
                        i += 1;
                    }
                    None => {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git config -f/--file requires a path argument".to_string()
                        })?;
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            next.as_encoded_bytes(),
                            "config --file",
                            true,
                        )?;
                        i += 2;
                    }
                }
                continue;
            }
            // 白名单放行常用只读/本地安全标志，其余未知可能影响路径的长选项直接拒绝
            if matches!(
                name,
                b"local"
                    | b"get"
                    | b"get-all"
                    | b"get-regexp"
                    | b"list"
                    | b"unset"
                    | b"unset-all"
                    | b"add"
                    | b"replace-all"
                    | b"bool"
                    | b"int"
                    | b"bool-or-int"
                    | b"null"
                    | b"show-origin"
                    | b"show-scope"
                    | b"name-only"
                    | b"fixed-value"
                    | b"no-includes"
                    | b"all"
            ) {
                if val_opt.is_some() {
                    return Err(format!(
                        "git config boolean option '--{}' does not accept '=' value",
                        String::from_utf8_lossy(name)
                    ));
                }
                i += 1;
                continue;
            }
            if matches!(name, b"default" | b"type" | b"value") {
                if val_opt.is_some() {
                    i += 1;
                } else if args.get(i + 1).is_some() {
                    i += 2;
                } else {
                    return Err(format!(
                        "git config '--{}' requires a value argument",
                        String::from_utf8_lossy(name)
                    ));
                }
                continue;
            }
            return Err(format!(
                "git config long option '--{}' is not allowed in fixture repo",
                String::from_utf8_lossy(name)
            ));
        }

        if bytes == b"-f" {
            let next = args
                .get(i + 1)
                .ok_or_else(|| "git config -f/--file requires a path argument".to_string())?;
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                next.as_encoded_bytes(),
                "config --file",
                true,
            )?;
            i += 2;
            continue;
        }
        if let Some(val) = bytes.strip_prefix(b"-f").filter(|v| !v.is_empty()) {
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                val,
                "config -f<file>",
                true,
            )?;
            i += 1;
            continue;
        }
        if bytes == b"-t" {
            if args.get(i + 1).is_none() {
                return Err("git config -t requires a type argument".to_string());
            }
            i += 2;
            continue;
        }
        if bytes.starts_with(b"-t") && bytes.len() > 2 {
            i += 1;
            continue;
        }
        if matches!(bytes, b"-z" | b"-l" | b"-F" | b"-h") {
            i += 1;
            continue;
        }
        if let Some(rest) = bytes.strip_prefix(b"-").filter(|r| !r.is_empty()) {
            // 允许负数字面量配置值（如 -1），拒绝未识别或组合短选项（防止 -lf/-zf 夹带 -f 绕过）
            if rest[0].is_ascii_digit() {
                i += 1;
                continue;
            }
            return Err(format!(
                "git config short option '{}' is not allowed in fixture repo",
                String::from_utf8_lossy(bytes)
            ));
        }
        i += 1;
    }
    Ok(())
}

fn is_remote_git_url_bytes(bytes: &[u8]) -> bool {
    if bytes.windows(3).any(|w| w == b"://") {
        return true;
    }
    if let Some(colon_pos) = bytes.iter().position(|&b| b == b':') {
        let before_colon = &bytes[..colon_pos];
        let has_sep = before_colon.iter().any(|&b| b == b'/' || b == b'\\');
        let is_win_drive = before_colon.len() == 1 && before_colon[0].is_ascii_alphabetic();
        if !has_sep && !is_win_drive && !before_colon.is_empty() {
            return true;
        }
    }
    false
}

fn derive_clone_target_dir_bytes(repo_spec: &[u8]) -> Option<Vec<u8>> {
    let mut trimmed = repo_spec;
    while let Some(&last) = trimmed.last() {
        if last == b'/' || last == b'\\' {
            trimmed = &trimmed[..trimmed.len() - 1];
        } else {
            break;
        }
    }
    if trimmed.is_empty() {
        return None;
    }
    let last_sep = trimmed
        .iter()
        .rposition(|&b| b == b'/' || b == b'\\' || b == b':');
    let base = match last_sep {
        Some(pos) => &trimmed[pos + 1..],
        None => trimmed,
    };
    let stripped = match base.strip_suffix(b".git") {
        Some(prefix) if !prefix.is_empty() => prefix,
        _ => base,
    };
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_vec())
    }
}

fn validate_clone_args(
    canonical_root: &Path,
    effective_cwd: &Path,
    args: &[&OsStr],
) -> Result<(), String> {
    let mut i = 0usize;
    let mut positionals: Vec<&[u8]> = Vec::new();
    let mut after_double_dash = false;
    while i < args.len() {
        let bytes = args[i].as_encoded_bytes();
        if !after_double_dash {
            if bytes == b"--" {
                after_double_dash = true;
                i += 1;
                continue;
            }
            if let Some((name, val_opt)) = split_long_option(bytes) {
                if long_opt_matches_prefix(name, b"template", 2) {
                    match val_opt {
                        Some(val) => {
                            if !val.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    val,
                                    "clone --template=",
                                    false,
                                )?;
                            }
                            i += 1;
                        }
                        None => {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git clone --template requires a path argument".to_string()
                            })?;
                            let next_bytes = next.as_encoded_bytes();
                            if !next_bytes.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next_bytes,
                                    "clone --template",
                                    false,
                                )?;
                            }
                            i += 2;
                        }
                    }
                    continue;
                }
                if long_opt_matches_prefix(name, b"separate-git-dir", 3) {
                    match val_opt {
                        Some(val) => {
                            validate_flag_path_within_root(
                                canonical_root,
                                effective_cwd,
                                val,
                                "clone --separate-git-dir=",
                                true,
                            )?;
                            i += 1;
                        }
                        None => {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git clone --separate-git-dir requires a path argument".to_string()
                            })?;
                            validate_flag_path_within_root(
                                canonical_root,
                                effective_cwd,
                                next.as_encoded_bytes(),
                                "clone --separate-git-dir",
                                true,
                            )?;
                            i += 2;
                        }
                    }
                    continue;
                }
                if long_opt_matches_prefix(name, b"reference-if-able", 3) {
                    match val_opt {
                        Some(val) => {
                            if !is_remote_git_url_bytes(val) {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    val,
                                    "clone --reference=",
                                    false,
                                )?;
                            }
                            i += 1;
                        }
                        None => {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git clone --reference requires a path argument".to_string()
                            })?;
                            let next_bytes = next.as_encoded_bytes();
                            if !is_remote_git_url_bytes(next_bytes) {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next_bytes,
                                    "clone --reference",
                                    false,
                                )?;
                            }
                            i += 2;
                        }
                    }
                    continue;
                }
                if long_opt_matches_prefix(name, b"config", 2) {
                    match val_opt {
                        Some(val) => {
                            validate_config_override(canonical_root, effective_cwd, val, false)?;
                            i += 1;
                        }
                        None => {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git clone -c/--config requires key=value".to_string()
                            })?;
                            validate_config_override(
                                canonical_root,
                                effective_cwd,
                                next.as_encoded_bytes(),
                                false,
                            )?;
                            i += 2;
                        }
                    }
                    continue;
                }
                if long_opt_matches_prefix(name, b"branch", 2)
                    || long_opt_matches_prefix(name, b"origin", 2)
                    || long_opt_matches_prefix(name, b"depth", 2)
                    || long_opt_matches_prefix(name, b"shallow-since", 9)
                    || long_opt_matches_prefix(name, b"shallow-exclude", 9)
                    || long_opt_matches_prefix(name, b"filter", 2)
                    || long_opt_matches_prefix(name, b"jobs", 2)
                    || long_opt_matches_prefix(name, b"upload-pack", 2)
                    || long_opt_matches_prefix(name, b"server-option", 3)
                    || long_opt_matches_prefix(name, b"bundle-uri", 2)
                    || long_opt_matches_prefix(name, b"revision", 3)
                {
                    if val_opt.is_some() {
                        i += 1;
                    } else if args.get(i + 1).is_some() {
                        i += 2;
                    } else {
                        return Err(format!(
                            "git clone option '--{}' requires a value argument",
                            String::from_utf8_lossy(name)
                        ));
                    }
                    continue;
                }
                if long_opt_matches_prefix(name, b"recurse-submodules", 5)
                    || matches!(name, b"recursive")
                {
                    i += 1;
                    continue;
                }
                const SAFE_CLONE_BOOL_LONG_OPTS: &[&[u8]] = &[
                    b"local",
                    b"no-hardlinks",
                    b"shared",
                    b"dissociate",
                    b"quiet",
                    b"verbose",
                    b"progress",
                    b"no-checkout",
                    b"bare",
                    b"mirror",
                    b"single-branch",
                    b"no-single-branch",
                    b"no-tags",
                    b"shallow-submodules",
                    b"no-shallow-submodules",
                    b"remote-submodules",
                    b"no-remote-submodules",
                    b"sparse",
                    b"reject-shallow",
                    b"no-reject-shallow",
                    b"also-filter-submodules",
                    b"ipv4",
                    b"ipv6",
                    b"help",
                ];
                if SAFE_CLONE_BOOL_LONG_OPTS.contains(&name) {
                    if val_opt.is_some() {
                        return Err(format!(
                            "git clone boolean option '--{}' does not accept '=' value",
                            String::from_utf8_lossy(name)
                        ));
                    }
                    i += 1;
                    continue;
                }
                return Err(format!(
                    "unsupported git clone long option '--{}' is rejected in fixture repo",
                    String::from_utf8_lossy(name)
                ));
            }
            if let Some(cluster) = bytes.strip_prefix(b"-").filter(|r| !r.is_empty()) {
                // 逐字节解析组合短选项（如 -qb main . <dir>、-qc key=val . <dir>），防止漏消费参数错位目标目录
                let mut consumed_extra = false;
                let mut idx = 0usize;
                while idx < cluster.len() {
                    match cluster[idx] {
                        b'l' | b's' | b'q' | b'v' | b'n' | b'4' | b'6' | b'h' => {
                            idx += 1;
                        }
                        b'c' => {
                            if idx + 1 < cluster.len() {
                                validate_config_override(
                                    canonical_root,
                                    effective_cwd,
                                    &cluster[idx + 1..],
                                    false,
                                )?;
                            } else {
                                let next = args.get(i + 1).ok_or_else(|| {
                                    "git clone -c/--config requires key=value".to_string()
                                })?;
                                validate_config_override(
                                    canonical_root,
                                    effective_cwd,
                                    next.as_encoded_bytes(),
                                    false,
                                )?;
                                consumed_extra = true;
                            }
                            break;
                        }
                        b'b' | b'o' | b'j' | b'u' => {
                            if idx + 1 >= cluster.len() {
                                if args.get(i + 1).is_none() {
                                    return Err(format!(
                                        "git clone short option '{}' requires a value argument",
                                        String::from_utf8_lossy(bytes)
                                    ));
                                }
                                consumed_extra = true;
                            }
                            break;
                        }
                        _ => {
                            return Err(format!(
                                "unsupported git clone short option '{}' is rejected in fixture repo",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                    }
                }
                i += if consumed_extra { 2 } else { 1 };
                continue;
            }
        }
        positionals.push(bytes);
        i += 1;
    }

    if let Some(&target_dir) = positionals.get(1) {
        validate_flag_path_within_root(
            canonical_root,
            effective_cwd,
            target_dir,
            "clone <directory>",
            true,
        )?;
    } else if let Some(&repo_spec) = positionals.first() {
        if let Some(default_dir) = derive_clone_target_dir_bytes(repo_spec) {
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                &default_dir,
                "clone <derived-directory>",
                true,
            )?;
        }
    }
    Ok(())
}

fn validate_worktree_args(
    canonical_root: &Path,
    effective_cwd: &Path,
    args: &[&OsStr],
) -> Result<(), String> {
    let mut i = 0usize;
    let mut action: Option<&[u8]> = None;
    while i < args.len() {
        let bytes = args[i].as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        if !bytes.starts_with(b"-") {
            action = Some(bytes);
            i += 1;
            break;
        }
        if matches!(
            bytes,
            b"-v" | b"--verbose" | b"-q" | b"--quiet" | b"-h" | b"--help"
        ) {
            i += 1;
            continue;
        }
        return Err(format!(
            "unsupported git worktree option '{}' before subcommand is rejected in fixture repo",
            String::from_utf8_lossy(bytes)
        ));
    }
    let Some(action) = action else {
        return Ok(());
    };
    let rest = &args[i..];
    if action == b"add" {
        const SAFE_WORKTREE_ADD_BOOL_LONG_OPTS: &[&[u8]] = &[
            b"force",
            b"detach",
            b"checkout",
            b"no-checkout",
            b"guess-remote",
            b"no-guess-remote",
            b"track",
            b"no-track",
            b"lock",
            b"quiet",
            b"orphan",
            b"relative-paths",
            b"no-relative-paths",
            b"help",
        ];
        let mut j = 0usize;
        let mut after_double_dash = false;
        while j < rest.len() {
            let bytes = rest[j].as_encoded_bytes();
            if !after_double_dash {
                if bytes == b"--" {
                    after_double_dash = true;
                    j += 1;
                    continue;
                }
                if let Some((name, val_opt)) = split_long_option(bytes) {
                    if long_opt_matches_prefix(name, b"reason", 2) {
                        if val_opt.is_some() {
                            j += 1;
                        } else if rest.get(j + 1).is_some() {
                            j += 2;
                        } else {
                            return Err(
                                "git worktree add --reason requires a value argument".to_string()
                            );
                        }
                        continue;
                    }
                    // `--orphan`、`--detach`、`--force` 等为无值布尔标志，绝不可跳过后续 `<path>` 参数
                    if SAFE_WORKTREE_ADD_BOOL_LONG_OPTS.contains(&name) {
                        if val_opt.is_some() {
                            return Err(format!(
                                "git worktree add boolean option '--{}' does not accept '=' value",
                                String::from_utf8_lossy(name)
                            ));
                        }
                        j += 1;
                        continue;
                    }
                    return Err(format!(
                        "unsupported git worktree add long option '--{}' is rejected in fixture repo",
                        String::from_utf8_lossy(name)
                    ));
                }
                if let Some(cluster) = bytes.strip_prefix(b"-").filter(|r| !r.is_empty()) {
                    // 逐字节解析组合短选项（如 worktree add -fb review <dir> HEAD），精确识别 -f 无参、-b/-B 消费新分支名
                    let mut consumed_extra = false;
                    let mut idx = 0usize;
                    while idx < cluster.len() {
                        match cluster[idx] {
                            b'f' | b'd' | b'q' | b'h' => {
                                idx += 1;
                            }
                            b'b' | b'B' => {
                                if idx + 1 >= cluster.len() {
                                    if rest.get(j + 1).is_none() {
                                        return Err(format!(
                                            "git worktree add short option '{}' requires a branch name argument",
                                            String::from_utf8_lossy(bytes)
                                        ));
                                    }
                                    consumed_extra = true;
                                }
                                break;
                            }
                            _ => {
                                return Err(format!(
                                    "unsupported git worktree add short option '{}' is rejected in fixture repo",
                                    String::from_utf8_lossy(bytes)
                                ));
                            }
                        }
                    }
                    j += if consumed_extra { 2 } else { 1 };
                    continue;
                }
            }
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                bytes,
                "worktree add <path>",
                true,
            )?;
            break;
        }
    } else if action == b"move" {
        const SAFE_WORKTREE_MOVE_BOOL_LONG_OPTS: &[&[u8]] = &[b"force", b"quiet", b"help"];
        let mut j = 0usize;
        let mut after_double_dash = false;
        let mut positionals: Vec<&[u8]> = Vec::new();
        while j < rest.len() {
            let bytes = rest[j].as_encoded_bytes();
            if !after_double_dash {
                if bytes == b"--" {
                    after_double_dash = true;
                    j += 1;
                    continue;
                }
                if let Some((name, val_opt)) = split_long_option(bytes) {
                    if long_opt_matches_prefix(name, b"reason", 2) {
                        if val_opt.is_some() {
                            j += 1;
                        } else if rest.get(j + 1).is_some() {
                            j += 2;
                        } else {
                            return Err(
                                "git worktree move --reason requires a value argument".to_string()
                            );
                        }
                        continue;
                    }
                    if SAFE_WORKTREE_MOVE_BOOL_LONG_OPTS.contains(&name) {
                        if val_opt.is_some() {
                            return Err(format!(
                                "git worktree move boolean option '--{}' does not accept '=' value",
                                String::from_utf8_lossy(name)
                            ));
                        }
                        j += 1;
                        continue;
                    }
                    return Err(format!(
                        "unsupported git worktree move long option '--{}' is rejected in fixture repo",
                        String::from_utf8_lossy(name)
                    ));
                }
                if let Some(cluster) = bytes.strip_prefix(b"-").filter(|r| !r.is_empty()) {
                    if !cluster.iter().all(|&b| matches!(b, b'f' | b'q' | b'h')) {
                        return Err(format!(
                            "unsupported git worktree move short option '{}' is rejected in fixture repo",
                            String::from_utf8_lossy(bytes)
                        ));
                    }
                    j += 1;
                    continue;
                }
            }
            positionals.push(bytes);
            j += 1;
        }
        if let Some(&wt) = positionals.first() {
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                wt,
                "worktree move <worktree>",
                false,
            )?;
        }
        if let Some(&new_path) = positionals.get(1) {
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                new_path,
                "worktree move <new-path>",
                true,
            )?;
        }
    }
    Ok(())
}

fn validate_archive_args(
    canonical_root: &Path,
    effective_cwd: &Path,
    args: &[&OsStr],
) -> Result<(), String> {
    let mut i = 0usize;
    while i < args.len() {
        let bytes = args[i].as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        if let Some((name, val_opt)) = split_long_option(bytes) {
            if long_opt_matches_prefix(name, b"output", 1) {
                match val_opt {
                    Some(val) => {
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            val,
                            "archive --output=",
                            true,
                        )?;
                        i += 1;
                    }
                    None => {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git archive -o/--output requires a path argument".to_string()
                        })?;
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            next.as_encoded_bytes(),
                            "archive --output",
                            true,
                        )?;
                        i += 2;
                    }
                }
                continue;
            }
            if val_opt.is_none()
                && (long_opt_matches_prefix(name, b"format", 2)
                    || long_opt_matches_prefix(name, b"prefix", 2)
                    || long_opt_matches_prefix(name, b"remote", 2)
                    || long_opt_matches_prefix(name, b"exec", 2)
                    || long_opt_matches_prefix(name, b"add-file", 5)
                    || long_opt_matches_prefix(name, b"add-virtual-file", 5)
                    || long_opt_matches_prefix(name, b"mtime", 2))
            {
                i = if i + 1 < args.len() { i + 2 } else { i + 1 };
                continue;
            }
            i += 1;
            continue;
        }
        if bytes == b"-o" {
            let next = args
                .get(i + 1)
                .ok_or_else(|| "git archive -o/--output requires a path argument".to_string())?;
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                next.as_encoded_bytes(),
                "archive --output",
                true,
            )?;
            i += 2;
            continue;
        }
        if let Some(val) = bytes.strip_prefix(b"-o").filter(|v| !v.is_empty()) {
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                val,
                "archive -o<file>",
                true,
            )?;
            i += 1;
            continue;
        }
        if let Some(rest) = bytes.strip_prefix(b"-").filter(|r| !r.is_empty()) {
            if let Some(pos) = rest.iter().position(|&b| b == b'o') {
                let prefix_flags = &rest[..pos];
                if prefix_flags
                    .iter()
                    .all(|&b| matches!(b, b'v' | b'l' | b'0'..=b'9'))
                {
                    if pos + 1 < rest.len() {
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            &rest[pos + 1..],
                            "archive -o<file>",
                            true,
                        )?;
                        i += 1;
                    } else {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git archive -o/--output requires a path argument".to_string()
                        })?;
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            next.as_encoded_bytes(),
                            "archive --output",
                            true,
                        )?;
                        i += 2;
                    }
                    continue;
                }
            }
        }
        i += 1;
    }
    Ok(())
}

fn validate_bundle_args(
    canonical_root: &Path,
    effective_cwd: &Path,
    args: &[&OsStr],
) -> Result<(), String> {
    let mut i = 0usize;
    let mut action: Option<&[u8]> = None;
    while i < args.len() {
        let bytes = args[i].as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        if !bytes.starts_with(b"-") {
            action = Some(bytes);
            i += 1;
            break;
        }
        i += 1;
    }
    if action == Some(b"create") {
        let mut j = i;
        let mut after_double_dash = false;
        while j < args.len() {
            let bytes = args[j].as_encoded_bytes();
            if !after_double_dash {
                if bytes == b"--" {
                    after_double_dash = true;
                    j += 1;
                    continue;
                }
                if let Some((name, val_opt)) = split_long_option(bytes) {
                    if val_opt.is_none() && long_opt_matches_prefix(name, b"version", 2) {
                        j = if j + 1 < args.len() { j + 2 } else { j + 1 };
                        continue;
                    }
                    j += 1;
                    continue;
                }
                if bytes.starts_with(b"-") {
                    j += 1;
                    continue;
                }
            }
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                bytes,
                "bundle create <file>",
                true,
            )?;
            break;
        }
    }
    Ok(())
}

fn validate_format_patch_args(
    canonical_root: &Path,
    effective_cwd: &Path,
    args: &[&OsStr],
) -> Result<(), String> {
    let mut i = 0usize;
    while i < args.len() {
        let bytes = args[i].as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        if let Some((name, val_opt)) = split_long_option(bytes) {
            // 同时覆盖 --output-directory 与继承自 diff 的 --output 及其所有前缀缩写（--o/--ou/--out*）
            if long_opt_matches_prefix(name, b"output-directory", 1) {
                match val_opt {
                    Some(val) => {
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            val,
                            "format-patch --output-directory=",
                            true,
                        )?;
                        i += 1;
                    }
                    None => {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git format-patch -o/--output-directory requires a path argument"
                                .to_string()
                        })?;
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            next.as_encoded_bytes(),
                            "format-patch --output-directory",
                            true,
                        )?;
                        i += 2;
                    }
                }
                continue;
            }
            if val_opt.is_none()
                && (long_opt_matches_prefix(name, b"subject-prefix", 4)
                    || long_opt_matches_prefix(name, b"to", 2)
                    || long_opt_matches_prefix(name, b"cc", 2)
                    || long_opt_matches_prefix(name, b"in-reply-to", 3)
                    || long_opt_matches_prefix(name, b"base", 2)
                    || long_opt_matches_prefix(name, b"reroll-count", 3)
                    || long_opt_matches_prefix(name, b"signature-file", 10)
                    || long_opt_matches_prefix(name, b"add-header", 3)
                    || long_opt_matches_prefix(name, b"start-number", 5)
                    || long_opt_matches_prefix(name, b"filename-max-length", 5))
            {
                i = if i + 1 < args.len() { i + 2 } else { i + 1 };
                continue;
            }
            i += 1;
            continue;
        }
        if bytes == b"-o" {
            let next = args.get(i + 1).ok_or_else(|| {
                "git format-patch -o/--output-directory requires a path argument".to_string()
            })?;
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                next.as_encoded_bytes(),
                "format-patch --output-directory",
                true,
            )?;
            i += 2;
            continue;
        }
        if let Some(val) = bytes.strip_prefix(b"-o").filter(|v| !v.is_empty()) {
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                val,
                "format-patch -o<dir>",
                true,
            )?;
            i += 1;
            continue;
        }
        if bytes == b"-v" {
            i = if i + 1 < args.len() { i + 2 } else { i + 1 };
            continue;
        }
        if let Some(rest) = bytes.strip_prefix(b"-").filter(|r| !r.is_empty()) {
            if let Some(pos) = rest.iter().position(|&b| b == b'o') {
                let prefix_flags = &rest[..pos];
                if prefix_flags.iter().all(|&b| {
                    matches!(
                        b,
                        b'k' | b's' | b'q' | b'n' | b'N' | b'p' | b'u' | b'w' | b'b'
                    )
                }) {
                    if pos + 1 < rest.len() {
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            &rest[pos + 1..],
                            "format-patch -o<dir>",
                            true,
                        )?;
                        i += 1;
                    } else {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git format-patch -o/--output-directory requires a path argument"
                                .to_string()
                        })?;
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            next.as_encoded_bytes(),
                            "format-patch --output-directory",
                            true,
                        )?;
                        i += 2;
                    }
                    continue;
                }
            }
        }
        i += 1;
    }
    Ok(())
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

/// 生成合法可解码的最小 RGBA PNG 样本字节
pub fn make_minimal_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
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

/// 生成合法可解码的基线 JPEG 样本字节
pub fn make_valid_baseline_jpeg(width: u16, height: u16) -> Vec<u8> {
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

/// 生成合法可解码的无损 VP8L WebP 样本字节
pub fn make_valid_vp8l_webp(width: u32, height: u32, g0: u8) -> Vec<u8> {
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

/// 生成合法可解码且通过安全审计的 SVG 样本文本
pub fn make_valid_svg(width: u32, height: u32, tag: &str, extra_elements: &str) -> String {
    let head = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" data-tag=\"{tag}\">"
    );
    format!("{head}{extra_elements}</svg>\n")
}

/// 生成合法可解码的 GIF89a 样本字节
pub fn make_valid_gif(width: u16, height: u16, rgb0: [u8; 3], rgb1: [u8; 3]) -> Vec<u8> {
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

/// 生成合法可解码的 PNG-in-ICO 样本字节
pub fn make_valid_ico(entries: &[(u8, u8, [u8; 4])]) -> Vec<u8> {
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
