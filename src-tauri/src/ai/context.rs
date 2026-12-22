//! 独立于 UI Diff 分块的 AI Commit 上下文提取器（基于不可变 `FixedIndexSnapshot` 与临时 `GIT_INDEX_FILE`）

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncRead;

use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState, ProcessRunner};
use crate::git::reader::{
    decode_repo_path_bytes, encode_repo_path_bytes, FixedIndexEntry, FixedIndexSnapshot,
};
use crate::git::state;
use crate::ipc::{AiCommitMode, AppError, FileChangeStatus, FileStatusEntry, HeadKind};
use crate::platform::{
    self, AuthMode, ExclusiveTempDir, PathResolutionMode, PipeEofMonitor, ProcessTreeHandle,
    TerminationOutcome,
};
use crate::repo_manager::RepoHandle;

/// Git SHA-1 空树对象 OID（精确 40 位十六进制：`4b825dc642cb6eb9a060e54bf8d69288fbee4904`）
pub use crate::git::reader::EMPTY_TREE_OID;

/// Git SHA-256 空树对象 OID（兼容 `extensions.objectFormat = sha256` 仓库）
const EMPTY_TREE_OID_SHA256: &str =
    "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// Git SHA-1 空 Blob 对象 OID（精确 40 位十六进制：`e69de29bb2d1d6434b8b29ae775ad8c2e48c5391`）
const EMPTY_BLOB_OID: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

/// Git SHA-256 空 Blob 对象 OID（兼容 `extensions.objectFormat = sha256` 仓库）
const EMPTY_BLOB_OID_SHA256: &str =
    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813";

/// AI Commit 上下文默认字符预算上限
pub const DEFAULT_AI_CONTEXT_CHAR_BUDGET: usize = 12_000;

/// AI Commit 上下文默认附带的近期提交标题条数上限
pub const DEFAULT_RECENT_TITLE_LIMIT: usize = 8;

/// AI 上下文只读 Git 命令超时上限（15 秒）
const AI_CONTEXT_GIT_TIMEOUT: Duration = Duration::from_secs(15);

/// 受监督子进程树取消/超时后的优雅终止宽限时间（与 `env_fix` 保持一致）
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);

/// 受监督子进程树强杀后的退出确认超时时间（与 `env_fix` 保持一致）
const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);

/// 受监督子进程 stdout/stderr 管道排流超时时间（与 `env_fix` 保持一致）
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

/// 单个 Hunk 参与均衡分配时的最小可读字符预算
const MIN_READABLE_HUNK_CHARS: usize = 72;

/// 纯只读 AI 上下文 Git 全局固定参数：
/// 禁用替换对象、禁可选锁、字面路径、禁 Split Index、禁刷新 Index、禁色、禁路径转义、锁定标准 Diff 前缀
const AI_GIT_GLOBAL_ARGS: &[&str] = &[
    "--no-replace-objects",
    "--no-optional-locks",
    "--literal-pathspecs",
    "-c",
    "core.splitIndex=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.quotePath=false",
    "-c",
    "gc.auto=0",
    "-c",
    "diff.autoRefreshIndex=false",
    "-c",
    "diff.noprefix=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.relative=false",
    "-c",
    "diff.renames=true",
    "-c",
    "color.ui=false",
];

/// AI Commit 上下文提取配置选项
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiContextOptions {
    /// 提交模式（普通提交或 Amend 修正上次提交）
    pub commit_mode: AiCommitMode,
    /// 最终提示文本的字符预算上限（按 Unicode 字符数计数，默认 `12_000`）
    pub char_budget: usize,
    /// 是否附带当前仓库近期提交标题作为风格参考（默认 `false`）
    pub include_recent_titles: bool,
    /// 附带近期提交标题的最大条数（默认 `8`）
    pub recent_title_limit: usize,
}

impl Default for AiContextOptions {
    fn default() -> Self {
        Self {
            commit_mode: AiCommitMode::Normal,
            char_budget: DEFAULT_AI_CONTEXT_CHAR_BUDGET,
            include_recent_titles: false,
            recent_title_limit: DEFAULT_RECENT_TITLE_LIMIT,
        }
    }
}

/// AI 提交上下文中的文件变更类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AiFileChangeKind {
    /// 新增文件
    Added,
    /// 修改文件
    Modified,
    /// 删除文件
    Deleted,
    /// 重命名文件（携带源路径）
    Renamed {
        #[serde(rename = "oldPath")]
        old_path: String,
    },
    /// 复制文件（携带源路径）
    Copied {
        #[serde(rename = "oldPath")]
        old_path: String,
    },
    /// 文件类型变更（例如普通文件与符号链接互变）
    TypeChanged,
    /// 二进制文件变更
    Binary,
}

/// AI 提交上下文中的单文件变更摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiContextFileSummary {
    /// 仓库内相对路径（沿用 `git::reader` 无碰撞编码）
    pub repo_path: String,
    /// 文件变更类型
    pub kind: AiFileChangeKind,
    /// 新增行数（二进制文件为 `None`）
    pub additions: Option<usize>,
    /// 删除行数（二进制文件为 `None`）
    pub deletions: Option<usize>,
    /// 是否为二进制文件
    pub is_binary: bool,
    /// 重命名或复制时的源路径
    pub old_path: Option<String>,
    /// 重命名或复制的相似度百分比（例如 `R100` 为 `Some(100)`）
    pub similarity: Option<u8>,
}

/// 独立于 UI Diff 分块的 AI Commit 上下文提取结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiCommitContext {
    /// 提交模式（普通提交或 Amend）
    pub commit_mode: AiCommitMode,
    /// 基线引用标签（`"HEAD"` / `"HEAD^1"` / `"EMPTY_TREE"`）
    pub base_ref_label: String,
    /// 对比基线的 Git 对象 OID（空树场景为对应空树对象 OID）
    pub base_oid: Option<String>,
    /// 绑定的不可变 `FixedIndexSnapshot` 标识
    pub snapshot_id: String,
    /// 绑定的 Index 版本号
    pub index_version: u64,
    /// 全量已暂存变更文件摘要列表（尊重开发者选择权，绝不按敏感文件名黑名单过滤）
    pub files: Vec<AiContextFileSummary>,
    /// 可选近期提交标题列表（关闭或 Unborn 仓库为空）
    pub recent_commit_titles: Vec<String>,
    /// `git diff --stat` 统计摘要文本
    pub stat_summary: String,
    /// 经均衡 Hunk 预算裁剪后的 Diff 正文（二进制文件仅保留统计摘要）
    pub diff_body: String,
    /// 最终 `prompt_text` 的 Unicode 字符总数
    pub total_chars: usize,
    /// 是否触发了字符预算裁剪
    pub truncated: bool,
    /// 可直接送入 AI 模型的完整结构化提示文本
    pub prompt_text: String,
}

/// 解析后的真实提交对比基线
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedBaseScope {
    base_ref_label: String,
    base_oid: String,
}

/// 构造 `GIT_ALTERNATE_OBJECT_DIRECTORIES` 跨平台值（单路径且无分隔符/引号时直接无损透传）
fn format_git_alternate_object_dirs(dirs: &[PathBuf]) -> Result<OsString, AppError> {
    if dirs.is_empty() {
        return Err(AppError::invalid_input(
            "At least one repository object directory is required for AI context isolation",
        ));
    }
    let sep = if matches!(
        platform::current_platform(),
        platform::PlatformTarget::Windows
    ) {
        ';'
    } else {
        ':'
    };

    if dirs.len() == 1 {
        let single = &dirs[0];
        let needs_quoting = single
            .to_str()
            .is_some_and(|s| s.starts_with('"') || s.contains(sep) || s.contains(['\n', '\r']));
        if !needs_quoting {
            return Ok(single.as_os_str().to_os_string());
        }
    }

    let any_needs_quoting = dirs.iter().any(|dir| {
        dir.to_str()
            .is_some_and(|s| s.starts_with('"') || s.contains(sep) || s.contains(['\n', '\r']))
    });
    if !any_needs_quoting {
        return std::env::join_paths(dirs).map_err(|err| {
            AppError::io_error(format!(
                "Failed to join GIT_ALTERNATE_OBJECT_DIRECTORIES paths: {err}"
            ))
        });
    }

    let mut joined = String::new();
    for (idx, dir) in dirs.iter().enumerate() {
        if idx > 0 {
            joined.push(sep);
        }
        let raw = dir.to_str().ok_or_else(|| {
            AppError::io_error(
                "Cannot C-quote non-UTF-8 alternate object directory containing separator",
            )
        })?;
        joined.push('"');
        for ch in raw.chars() {
            match ch {
                '\\' => joined.push_str("\\\\"),
                '"' => joined.push_str("\\\""),
                '\n' => joined.push_str("\\n"),
                '\r' => joined.push_str("\\r"),
                other => joined.push(other),
            }
        }
        joined.push('"');
    }
    Ok(OsString::from(joined))
}

/// AI 上下文专用排他隔离执行环境（RAII 守卫）：
/// - 在排他临时目录内建立彻底隔离的临时 `GIT_DIR`（含最小 `HEAD`、空 `refs/`、空 `objects/` 与空/最小 `config`）；
/// - 通过 `GIT_OBJECT_DIRECTORY` 指向空临时对象目录、`GIT_ALTERNATE_OBJECT_DIRECTORIES` 仅提供真实仓库对象库的只读访问；
/// - 统一禁用系统/全局配置并清理继承 `GIT_CONFIG_PARAMETERS`，锁定空 `hooks/`（`core.hooksPath`）、
///   空 `worktree/`（`GIT_WORK_TREE` 与子进程 `cwd`）、空 `empty.gitattributes` 与独立临时 `GIT_INDEX_FILE`；
/// - 彻底阻断传统与 Git 2.54+ 配置型 `hook.<name>.event=post-index-change` Hook 加载执行，绝不触碰真实 `.git`。
struct AiGitIsolationEnv {
    temp_dir: ExclusiveTempDir,
    hooks_dir: PathBuf,
    empty_worktree_dir: PathBuf,
    empty_attributes_file: PathBuf,
    empty_gitconfig_file: PathBuf,
    isolated_git_dir: PathBuf,
    isolated_objects_dir: PathBuf,
    real_alternate_object_dirs: OsString,
    index_path: PathBuf,
    canonical_git_dir: PathBuf,
    canonical_common_dir: PathBuf,
}

impl AiGitIsolationEnv {
    /// 在系统临时目录中排他创建彻底隔离的临时 `GIT_DIR`、空 hooks 目录、空工作树、空配置与空属性文件
    fn create_blocking(
        canonical_git_dir: PathBuf,
        canonical_common_dir: PathBuf,
        is_sha256: bool,
    ) -> Result<Self, AppError> {
        let temp_dir = ExclusiveTempDir::new("turret-ai-context").map_err(|err| {
            AppError::io_error(format!(
                "Failed to create temporary directory for AI context isolation: {err}"
            ))
        })?;
        let hooks_dir = temp_dir.path().join("hooks");
        fs::create_dir(&hooks_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to create isolated empty hooks dir {}: {err}",
                hooks_dir.display()
            ))
        })?;
        let empty_worktree_dir = temp_dir.path().join("worktree");
        fs::create_dir(&empty_worktree_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to create isolated empty worktree dir {}: {err}",
                empty_worktree_dir.display()
            ))
        })?;
        let empty_attributes_file = temp_dir.path().join("empty.gitattributes");
        fs::write(&empty_attributes_file, b"").map_err(|err| {
            AppError::io_error(format!(
                "Failed to create isolated empty attributes file {}: {err}",
                empty_attributes_file.display()
            ))
        })?;
        let empty_gitconfig_file = temp_dir.path().join("empty.gitconfig");
        fs::write(&empty_gitconfig_file, b"").map_err(|err| {
            AppError::io_error(format!(
                "Failed to create isolated empty gitconfig file {}: {err}",
                empty_gitconfig_file.display()
            ))
        })?;

        // 建立彻底隔离的临时 GIT_DIR（最小 HEAD + 空 refs/ + 空 objects/ + 空 config，SHA-256 仓库仅声明对象格式）
        let isolated_git_dir = temp_dir.path().join("isolated-git-dir");
        fs::create_dir(&isolated_git_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to create isolated GIT_DIR {}: {err}",
                isolated_git_dir.display()
            ))
        })?;
        let isolated_objects_dir = isolated_git_dir.join("objects");
        fs::create_dir(&isolated_objects_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to create isolated objects dir {}: {err}",
                isolated_objects_dir.display()
            ))
        })?;
        let isolated_refs_dir = isolated_git_dir.join("refs");
        fs::create_dir(&isolated_refs_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to create isolated refs dir {}: {err}",
                isolated_refs_dir.display()
            ))
        })?;
        fs::write(isolated_git_dir.join("HEAD"), b"ref: refs/heads/main\n").map_err(|err| {
            AppError::io_error(format!(
                "Failed to write minimal isolated HEAD in {}: {err}",
                isolated_git_dir.display()
            ))
        })?;
        let isolated_config_bytes: &[u8] = if is_sha256 {
            b"[core]\n\trepositoryformatversion = 1\n[extensions]\n\tobjectformat = sha256\n"
        } else {
            b""
        };
        fs::write(isolated_git_dir.join("config"), isolated_config_bytes).map_err(|err| {
            AppError::io_error(format!(
                "Failed to write isolated config in {}: {err}",
                isolated_git_dir.display()
            ))
        })?;

        // 浅克隆仓库同步只读复制纯 OID 边界文件 shallow，确保 `git log` 识别截断边界且不读取真实仓库 config
        let shallow_src = if canonical_git_dir.join("shallow").is_file() {
            Some(canonical_git_dir.join("shallow"))
        } else if canonical_common_dir != canonical_git_dir
            && canonical_common_dir.join("shallow").is_file()
        {
            Some(canonical_common_dir.join("shallow"))
        } else {
            None
        };
        if let Some(src) = shallow_src {
            let _ = fs::copy(&src, isolated_git_dir.join("shallow"));
        }

        // 仅通过 GIT_ALTERNATE_OBJECT_DIRECTORIES 只读挂载真实仓库对象库，严禁暴露真实 GIT_DIR/config
        let common_objects = canonical_common_dir.join("objects");
        let git_objects = canonical_git_dir.join("objects");
        let mut alt_dirs = Vec::with_capacity(2);
        if common_objects.is_dir() || !git_objects.is_dir() {
            alt_dirs.push(common_objects);
        }
        if canonical_git_dir != canonical_common_dir && git_objects.is_dir() {
            alt_dirs.push(git_objects);
        }
        let real_alternate_object_dirs = format_git_alternate_object_dirs(&alt_dirs)?;
        let index_path = temp_dir.path().join("index");

        Ok(Self {
            temp_dir,
            hooks_dir,
            empty_worktree_dir,
            empty_attributes_file,
            empty_gitconfig_file,
            isolated_git_dir,
            isolated_objects_dir,
            real_alternate_object_dirs,
            index_path,
            canonical_git_dir,
            canonical_common_dir,
        })
    }

    fn temp_root(&self) -> &Path {
        self.temp_dir.path()
    }

    /// 检查仓库是否存在浅克隆边界标记文件 `shallow`
    fn is_shallow_repo(&self) -> bool {
        self.canonical_git_dir.join("shallow").is_file()
            || (self.canonical_common_dir != self.canonical_git_dir
                && self.canonical_common_dir.join("shallow").is_file())
    }

    /// 构造带全套隔离参数与环境变量的跨平台 Git 命令（彻底隔离本地/全局/系统配置与配置型 Hook）
    fn build_git_command(
        &self,
        runner: &ProcessRunner,
        subcommand_args: &[OsString],
        use_temp_index: bool,
    ) -> std::process::Command {
        let mut full_args: Vec<OsString> =
            Vec::with_capacity(AI_GIT_GLOBAL_ARGS.len() + 4 + subcommand_args.len());
        for arg in AI_GIT_GLOBAL_ARGS {
            full_args.push(OsString::from(arg));
        }
        let mut hooks_cfg = OsString::from("core.hooksPath=");
        hooks_cfg.push(&self.hooks_dir);
        full_args.push(OsString::from("-c"));
        full_args.push(hooks_cfg);

        let mut attr_cfg = OsString::from("core.attributesFile=");
        attr_cfg.push(&self.empty_attributes_file);
        full_args.push(OsString::from("-c"));
        full_args.push(attr_cfg);

        full_args.extend(subcommand_args.iter().cloned());

        let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
        let mut cmd = runner.build_git_std_command(
            None,
            &arg_refs,
            Some(&self.empty_worktree_dir),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        // 清理可能干扰隔离配置的外部环境变量，绝不传递真实仓库 GIT_COMMON_DIR
        cmd.env_remove("GIT_COMMON_DIR");
        cmd.env_remove("GIT_CONFIG");
        cmd.env_remove("GIT_CONFIG_PARAMETERS");
        cmd.env_remove("GIT_INDEX_FILE");

        cmd.env("GIT_OPTIONAL_LOCKS", "0");
        cmd.env("GIT_NO_REPLACE_OBJECTS", "1");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("GIT_CONFIG_GLOBAL", &self.empty_gitconfig_file);
        cmd.env("GIT_CONFIG_SYSTEM", &self.empty_gitconfig_file);
        cmd.env("GIT_CONFIG_COUNT", "1");
        cmd.env("GIT_CONFIG_KEY_0", "core.hooksPath");
        cmd.env("GIT_CONFIG_VALUE_0", &self.hooks_dir);

        cmd.env("GIT_DIR", &self.isolated_git_dir);
        cmd.env("GIT_OBJECT_DIRECTORY", &self.isolated_objects_dir);
        cmd.env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            &self.real_alternate_object_dirs,
        );
        cmd.env("GIT_WORK_TREE", &self.empty_worktree_dir);
        if use_temp_index {
            cmd.env("GIT_INDEX_FILE", &self.index_path);
        }
        cmd
    }
}

/// 基于仓库句柄与不可变 `FixedIndexSnapshot` 纯只读构建 AI Commit 上下文（绝不占写锁、绝不改真实 `.git/index`）
pub async fn build_ai_commit_context(
    handle: &RepoHandle,
    fixed: &FixedIndexSnapshot,
    options: AiContextOptions,
    cancel: Option<&CancellationToken>,
) -> Result<AiCommitContext, AppError> {
    check_cancelled(cancel, "AI commit context build cancelled before start")?;

    if fixed.repo_id != handle.repo_id() {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "FixedIndexSnapshot repo_id '{}' does not match RepoHandle '{}'",
                fixed.repo_id,
                handle.repo_id()
            ),
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }

    // 通过纯只读入口校验仓库身份并获取 `EnvFixState`（绝不占用仓库写锁）
    let env_state = handle
        .run_readonly_task(cancel, |ctx| async move { Ok(ctx.env_state) })
        .await?;

    build_ai_commit_context_with_env(fixed, options, &env_state, cancel).await
}

/// 使用显式 `EnvFixState` 基于不可变 `FixedIndexSnapshot` 纯只读构建 AI Commit 上下文
pub async fn build_ai_commit_context_with_env(
    fixed: &FixedIndexSnapshot,
    options: AiContextOptions,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<AiCommitContext, AppError> {
    check_cancelled(cancel, "AI commit context build cancelled before start")?;

    // 1. 优先拦截未合并冲突快照（任意 stage != 0 或冲突条目一律拒绝生成普通提交上下文）
    ensure_no_unmerged_conflicts(fixed)?;

    // 2. 校验仓库物理身份、解析规范化 `GIT_DIR` / `GIT_COMMON_DIR` 并创建全链路排他隔离环境
    let worktree_raw = PathBuf::from(&fixed.worktree_path);
    let expected_git_raw = PathBuf::from(&fixed.git_dir_path);
    let snapshot_id_owned = fixed.snapshot_id.clone();
    let (isolation, is_sha256) = tokio::task::spawn_blocking(move || {
        let paths = state::resolve_git_paths(&worktree_raw)?;
        let _canon_wt = fs::canonicalize(&paths.worktree_root).map_err(|err| {
            AppError::io_error(format!(
                "Failed to canonicalize worktree root {}: {err}",
                paths.worktree_root.display()
            ))
        })?;
        let canon_git = fs::canonicalize(&paths.git_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to canonicalize git_dir {}: {err}",
                paths.git_dir.display()
            ))
        })?;
        let canon_common = fs::canonicalize(&paths.common_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to canonicalize common_dir {}: {err}",
                paths.common_dir.display()
            ))
        })?;
        let expected_canon_git = fs::canonicalize(&expected_git_raw).unwrap_or(expected_git_raw);
        if canon_git != expected_canon_git {
            return Err(AppError::stale_state(
                format!("Repository identity drifted from fixed snapshot '{snapshot_id_owned}'"),
                None,
                None,
                None,
            ));
        }
        let sha256 = is_sha256_repo(&canon_git, &canon_common);
        let isolation = AiGitIsolationEnv::create_blocking(canon_git, canon_common, sha256)?;
        Ok::<_, AppError>((isolation, sha256))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining AI context repository identity verification: {err}"
        ))
    })??;

    let runner = ProcessRunner::new(env_state.clone());
    let empty_tree_oid = if is_sha256 {
        EMPTY_TREE_OID_SHA256
    } else {
        EMPTY_TREE_OID
    };
    let empty_blob_oid = if is_sha256 {
        EMPTY_BLOB_OID_SHA256
    } else {
        EMPTY_BLOB_OID
    };

    // 3. 严格对齐提交模式与不可变 HEAD 提交对象解析对比基线（浅克隆缺失父提交绝不退回空树）
    let base_scope = resolve_commit_base_scope(
        &runner,
        &isolation,
        fixed,
        options.commit_mode,
        empty_tree_oid,
        cancel,
    )
    .await?;

    check_cancelled(cancel, "AI commit context build cancelled before indexing")?;

    // 4. 识别并排除 Intent-to-Add（`git add -N`）条目，同时精确保留真正暂存的空文件
    let materializable_entries =
        filter_materializable_entries(&runner, &isolation, fixed, empty_blob_oid, cancel).await?;

    // 5. 在隔离环境下物化临时索引，并立即通过只读 `git ls-files --stage -z` 校验物化条目与预期完全一致
    materialize_and_verify_temp_index(&runner, &isolation, &materializable_entries, cancel).await?;

    // 6. 在隔离临时索引上运行 `--name-status -z` 获取精确变更类型与重命名/复制映射
    let name_status_args = [
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("-M"),
        OsString::from("-C"),
        OsString::from("--name-status"),
        OsString::from("-z"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(&base_scope.base_oid),
        OsString::from("--"),
    ];
    let name_status_out = run_isolated_git(
        &runner,
        &isolation,
        &name_status_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &name_status_out,
        "git diff --cached --name-status failed while building AI context",
    )?;
    let raw_statuses = parse_name_status_z(&name_status_out.stdout)?;

    // 空暂存范围立即返回结构化 `InvalidInput`，绝不暗中暂存
    if raw_statuses.is_empty() {
        return Err(build_empty_staged_scope_error(
            options.commit_mode,
            &base_scope.base_ref_label,
        ));
    }

    // 7. 运行 `--numstat -z` 获取增删行数与二进制标识
    let numstat_args = [
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("-M"),
        OsString::from("-C"),
        OsString::from("--numstat"),
        OsString::from("-z"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(&base_scope.base_oid),
        OsString::from("--"),
    ];
    let numstat_out = run_isolated_git(
        &runner,
        &isolation,
        &numstat_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &numstat_out,
        "git diff --cached --numstat failed while building AI context",
    )?;
    let numstat_map = parse_numstat_z(&numstat_out.stdout)?;
    let mut files = merge_file_summaries(&raw_statuses, &numstat_map);

    // 8. 运行 `--stat` 获取人类可读统计摘要
    let stat_args = [
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("-M"),
        OsString::from("-C"),
        OsString::from("--stat=120"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(&base_scope.base_oid),
        OsString::from("--"),
    ];
    let stat_out = run_isolated_git(
        &runner,
        &isolation,
        &stat_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &stat_out,
        "git diff --cached --stat failed while building AI context",
    )?;
    let stat_summary = String::from_utf8_lossy(&stat_out.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_string();

    // 9. 运行 `-U3` 获取纯临时索引范围的文本差异（不传 `--binary`，二进制仅保留简短提示）
    let diff_args = [
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("-M"),
        OsString::from("-C"),
        OsString::from("-U3"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(&base_scope.base_oid),
        OsString::from("--"),
    ];
    let diff_out = run_isolated_git(
        &runner,
        &isolation,
        &diff_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &diff_out,
        "git diff --cached -U3 failed while building AI context",
    )?;

    // 10. 可选只读拉取近期提交标题（Unborn 或关闭时返回空列表且不报错，复用同一隔离环境）
    let recent_commit_titles =
        fetch_recent_commit_titles(&runner, &isolation, fixed, &options, cancel).await?;

    // 所有受监督子进程均已确认退出并回收，显式提前释放排他临时目录
    drop(isolation);

    check_cancelled(
        cancel,
        "AI commit context build cancelled before formatting",
    )?;

    // 11. 解析文本 Diff 为按文件与 Hunk 分层的结构，同步补全二进制标记并按均衡预算裁剪组装提示文本
    let diff_raw_text = String::from_utf8_lossy(&diff_out.stdout);
    let parsed_sections = parse_unified_diff_sections(&diff_raw_text, &mut files);

    let budgeted = build_budgeted_prompt(
        &options,
        &base_scope,
        &files,
        &recent_commit_titles,
        &stat_summary,
        &parsed_sections,
    );

    Ok(AiCommitContext {
        commit_mode: options.commit_mode,
        base_ref_label: base_scope.base_ref_label,
        base_oid: Some(base_scope.base_oid),
        snapshot_id: fixed.snapshot_id.clone(),
        index_version: fixed.index_version,
        files,
        recent_commit_titles,
        stat_summary,
        diff_body: budgeted.diff_body,
        total_chars: budgeted.total_chars,
        truncated: budgeted.truncated,
        prompt_text: budgeted.prompt_text,
    })
}

/// 校验固定快照不存在未合并冲突条目（任意 `stage != 0` 或冲突状态立即返回 `RepoConflict`）
fn ensure_no_unmerged_conflicts(fixed: &FixedIndexSnapshot) -> Result<(), AppError> {
    let mut conflicted_paths: BTreeSet<String> = BTreeSet::new();
    for entry in &fixed.entries {
        if entry.stage != 0 {
            conflicted_paths.insert(entry.repo_path.clone());
        }
    }
    for file in &fixed.files {
        if file.is_conflicted
            || file.index_status == FileChangeStatus::Conflicted
            || file.worktree_status == FileChangeStatus::Conflicted
        {
            conflicted_paths.insert(file.repo_path.clone());
        }
    }
    if !conflicted_paths.is_empty() {
        let paths_vec: Vec<String> = conflicted_paths.into_iter().collect();
        let mut err = AppError::repo_conflict(
            format!(
                "Cannot build AI commit context while {} unmerged conflict path(s) exist in the index",
                paths_vec.len()
            ),
            None,
            None,
            Some(fixed.index_version),
        );
        err.details = Some(serde_json::json!({
            "reason": "unresolved_conflicts",
            "conflictedPaths": paths_vec,
        }));
        return Err(err);
    }
    Ok(())
}

/// 解析不可变提交对象（`git --no-replace-objects cat-file commit <oid>`）头部中的原始 `parent <oid>` 列表（仅扫描首个空行之前）
fn parse_commit_parent_oids(raw_commit: &[u8]) -> Result<Vec<String>, AppError> {
    let mut saw_tree = false;
    let mut parents = Vec::new();

    for raw_line in raw_commit.split(|&b| b == b'\n') {
        if raw_line.is_empty() {
            break;
        }
        if let Some(tree_bytes) = raw_line.strip_prefix(b"tree ") {
            let tree_str = std::str::from_utf8(tree_bytes).map_err(|_| {
                AppError::git_error(
                    "Malformed non-UTF-8 tree header in commit object",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?;
            validate_oid_str(tree_str, "commit tree header")?;
            saw_tree = true;
        } else if let Some(parent_bytes) = raw_line.strip_prefix(b"parent ") {
            let parent_str = std::str::from_utf8(parent_bytes).map_err(|_| {
                AppError::git_error(
                    "Malformed non-UTF-8 parent header in commit object",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?;
            validate_oid_str(parent_str, "commit parent header")?;
            parents.push(parent_str.to_ascii_lowercase());
        }
    }

    if !saw_tree {
        return Err(AppError::git_error(
            "Malformed commit object: missing required 'tree' header",
            None,
            None,
            None,
            None,
            None,
        ));
    }

    Ok(parents)
}

/// 根据提交模式与 `FixedIndexSnapshot` 的不可变 HEAD 状态解析真实对比基线
async fn resolve_commit_base_scope(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    fixed: &FixedIndexSnapshot,
    commit_mode: AiCommitMode,
    empty_tree_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<ResolvedBaseScope, AppError> {
    match commit_mode {
        AiCommitMode::Normal => match fixed.head_kind {
            HeadKind::Unborn => Ok(ResolvedBaseScope {
                base_ref_label: "EMPTY_TREE".to_string(),
                base_oid: empty_tree_oid.to_string(),
            }),
            HeadKind::Normal | HeadKind::Detached => {
                let head_oid = fixed.head_oid.as_deref().ok_or_else(|| {
                    AppError::invalid_input(
                        "FixedIndexSnapshot has Normal/Detached HEAD without a valid head_oid",
                    )
                })?;
                validate_oid_str(head_oid, "fixed.head_oid")?;
                Ok(ResolvedBaseScope {
                    base_ref_label: "HEAD".to_string(),
                    base_oid: head_oid.to_ascii_lowercase(),
                })
            }
        },
        AiCommitMode::Amend => {
            if fixed.head_kind == HeadKind::Unborn {
                let mut err = AppError::invalid_input(
                    "Cannot build amend commit context on an unborn HEAD with no existing commits",
                );
                err.details = Some(serde_json::json!({
                    "reason": "amend_unborn_head",
                    "commitMode": "amend",
                }));
                return Err(err);
            }

            let head_oid = fixed.head_oid.as_deref().ok_or_else(|| {
                AppError::invalid_input(
                    "FixedIndexSnapshot is missing head_oid required for Amend mode",
                )
            })?;
            validate_oid_str(head_oid, "fixed.head_oid")?;

            // 通过 `--no-replace-objects cat-file commit <head_oid>` 解析不可变提交对象头部的原始 `parent` 行，
            // 避免浅克隆边界下 `rev-list --parents -n 1` 丢失父提交而被误判为根提交。
            let cat_args = [
                OsString::from("cat-file"),
                OsString::from("commit"),
                OsString::from(head_oid),
            ];
            let cat_out = run_isolated_git(
                runner,
                isolation,
                &cat_args,
                false,
                cancel,
                AI_CONTEXT_GIT_TIMEOUT,
            )
            .await?;
            if cat_out.cancelled {
                return Err(AppError::cancelled(
                    None,
                    "AI commit context cancelled while reading Amend HEAD commit object",
                    None,
                    None,
                ));
            }
            if !cat_out.success {
                return Err(AppError::stale_state(
                    format!(
                        "Fixed snapshot HEAD commit '{head_oid}' is no longer readable for Amend: {}",
                        cat_out.sanitized_stderr()
                    ),
                    None,
                    None,
                    None,
                ));
            }

            let parents = parse_commit_parent_oids(&cat_out.stdout)?;
            if let Some(first_parent) = parents.first() {
                // 使用 `--no-replace-objects` 严格校验首父提交及其根树在本地对象库中真实可读（浅克隆缺失父提交绝不退回空树）
                let type_args = [
                    OsString::from("cat-file"),
                    OsString::from("-t"),
                    OsString::from(first_parent),
                ];
                let type_out = run_isolated_git(
                    runner,
                    isolation,
                    &type_args,
                    false,
                    cancel,
                    AI_CONTEXT_GIT_TIMEOUT,
                )
                .await?;
                if type_out.cancelled {
                    return Err(AppError::cancelled(
                        None,
                        "AI commit context cancelled while verifying Amend parent commit",
                        None,
                        None,
                    ));
                }
                let parent_type_ok =
                    type_out.success && trim_ascii_bytes(&type_out.stdout) == b"commit";

                let parent_tree_ok = if parent_type_ok {
                    let tree_args = [
                        OsString::from("cat-file"),
                        OsString::from("-e"),
                        OsString::from(format!("{first_parent}^{{tree}}")),
                    ];
                    let tree_out = run_isolated_git(
                        runner,
                        isolation,
                        &tree_args,
                        false,
                        cancel,
                        AI_CONTEXT_GIT_TIMEOUT,
                    )
                    .await?;
                    if tree_out.cancelled {
                        return Err(AppError::cancelled(
                            None,
                            "AI commit context cancelled while verifying Amend parent tree",
                            None,
                            None,
                        ));
                    }
                    tree_out.success
                } else {
                    false
                };

                if !parent_type_ok || !parent_tree_ok {
                    let is_shallow = isolation.is_shallow_repo();
                    let mut err = AppError::invalid_input(format!(
                        "Cannot build amend commit context: parent commit '{first_parent}' of '{head_oid}' is missing or unreadable locally{}; refusing to fall back to empty tree",
                        if is_shallow {
                            " (shallow clone boundary)"
                        } else {
                            ""
                        }
                    ));
                    err.details = Some(serde_json::json!({
                        "reason": "missing_parent_commit",
                        "commitMode": "amend",
                        "headOid": head_oid,
                        "missingParentOid": first_parent,
                        "isShallow": is_shallow,
                    }));
                    return Err(err);
                }

                Ok(ResolvedBaseScope {
                    base_ref_label: "HEAD^1".to_string(),
                    base_oid: first_parent.clone(),
                })
            } else {
                // 原始提交对象头部确实没有任何 `parent` 行：真根提交，对比空树对象
                Ok(ResolvedBaseScope {
                    base_ref_label: "EMPTY_TREE".to_string(),
                    base_oid: empty_tree_oid.to_string(),
                })
            }
        }
    }
}

/// 过滤固定快照条目：排除 Intent-to-Add（`git add -N` / `CE_INTENT_TO_ADD`），同时精确保留真正暂存的空文件
async fn filter_materializable_entries(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    fixed: &FixedIndexSnapshot,
    empty_blob_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<FixedIndexEntry>, AppError> {
    let status_by_path: HashMap<&str, &FileStatusEntry> = fixed
        .files
        .iter()
        .map(|f| (f.repo_path.as_str(), f))
        .collect();

    // 找出需要借助 HEAD 树消歧的空 blob 条目：
    // 1) 未出现在 `fixed.files` 中（区分“HEAD 既有未改空文件”与“`git add -N` 后删工作区文件”）；
    // 2) 出现在 `fixed.files` 中且暂存列为 `Unmodified`、工作区列非 `Added`
    //    （如 `ita_empty.txt` 与 `ita_deleted.txt` 共存时，工作区重命名检测产生 ` R`，覆盖了原本的 ` A`）
    let has_ambiguous_empty = fixed.entries.iter().any(|entry| {
        entry.stage == 0
            && entry.mode != 0o160000
            && entry.blob_oid.eq_ignore_ascii_case(empty_blob_oid)
            && match status_by_path.get(entry.repo_path.as_str()) {
                None => true,
                Some(file_status) => {
                    file_status.index_status == FileChangeStatus::Unmodified
                        && file_status.worktree_status != FileChangeStatus::Added
                }
            }
    });

    let head_tree_paths: HashSet<String> = match (
        has_ambiguous_empty && fixed.head_kind != HeadKind::Unborn,
        fixed.head_oid.as_deref(),
    ) {
        (true, Some(head_oid)) => {
            validate_oid_str(head_oid, "fixed.head_oid")?;
            read_tree_paths_readonly(runner, isolation, head_oid, cancel).await?
        }
        _ => HashSet::new(),
    };

    let mut kept = Vec::with_capacity(fixed.entries.len());
    for entry in &fixed.entries {
        if is_intent_to_add_entry(entry, empty_blob_oid, &status_by_path, &head_tree_paths) {
            continue;
        }
        kept.push(entry.clone());
    }
    Ok(kept)
}

/// 判断单条 `FixedIndexEntry` 是否为 Intent-to-Add（`git add -N`）占位条目
fn is_intent_to_add_entry(
    entry: &FixedIndexEntry,
    empty_blob_oid: &str,
    status_by_path: &HashMap<&str, &FileStatusEntry>,
    head_tree_paths: &HashSet<String>,
) -> bool {
    if entry.stage != 0
        || entry.mode == 0o160000
        || !entry.blob_oid.eq_ignore_ascii_case(empty_blob_oid)
    {
        return false;
    }
    match status_by_path.get(entry.repo_path.as_str()) {
        Some(file_status) => {
            // `git add -N` 在工作区存在文件时 porcelain 工作区列通常为 `Added`（` A` / `DA`）；
            // 若先 `git rm --cached` 再 `git add -N` 并删工作区文件，则暂存列为 `Deleted`（`D `），
            // 正常删除条目绝不应留在 index 中；
            // 若工作区重命名检测把 ` A` 覆盖为 ` R` 等（暂存列仍为 `Unmodified`），
            // 不在 HEAD 树中却处于 Unmodified 暂存列的空 blob 条目必然是 Intent-to-Add；
            // 真正暂存空文件暂存列为 `Added`/`Modified`/`Renamed`/`Copied`/`TypeChanged`。
            if file_status.worktree_status == FileChangeStatus::Added
                || file_status.index_status == FileChangeStatus::Deleted
            {
                true
            } else if file_status.index_status == FileChangeStatus::Unmodified {
                !head_tree_paths.contains(&entry.repo_path)
            } else {
                false
            }
        }
        None => !head_tree_paths.contains(&entry.repo_path),
    }
}

/// 纯只读列出指定提交树中的所有路径（无碰撞编码）
async fn read_tree_paths_readonly(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    commit_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<HashSet<String>, AppError> {
    let args = [
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-z"),
        OsString::from("--name-only"),
        OsString::from(commit_oid),
    ];
    let out = run_isolated_git(
        runner,
        isolation,
        &args,
        false,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &out,
        "git ls-tree -r -z --name-only failed while checking intent-to-add entries",
    )?;
    let mut paths = HashSet::new();
    for raw_path in out.stdout.split(|&b| b == 0) {
        if !raw_path.is_empty() {
            paths.insert(encode_repo_path_bytes(raw_path));
        }
    }
    Ok(paths)
}

/// 在排他隔离环境内将预期条目物化到临时 `GIT_INDEX_FILE`，随后通过只读 `git ls-files --stage -z` 严格校验物化结果完全一致
async fn materialize_and_verify_temp_index(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    entries: &[FixedIndexEntry],
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    check_cancelled(
        cancel,
        "AI commit context cancelled before temp index setup",
    )?;

    if entries.is_empty() {
        let empty_args = [OsString::from("read-tree"), OsString::from("--empty")];
        let out = run_isolated_git(
            runner,
            isolation,
            &empty_args,
            true,
            cancel,
            AI_CONTEXT_GIT_TIMEOUT,
        )
        .await?;
        ensure_git_success(
            &out,
            "git read-tree --empty failed while initializing empty temp index",
        )?;
    } else {
        // 使用 `git update-index -z --index-info` 的 `<mode> <oid> <stage>\t<raw_path>\0` 原始字节格式
        let mut payload = Vec::with_capacity(entries.len().saturating_mul(96));
        let mut seen_paths: HashSet<&str> = HashSet::with_capacity(entries.len());
        for entry in entries {
            if entry.stage != 0 {
                return Err(AppError::repo_conflict(
                    format!(
                        "Refusing to materialize unmerged stage {} entry '{}' into temporary AI index",
                        entry.stage, entry.repo_path
                    ),
                    None,
                    None,
                    None,
                ));
            }
            validate_oid_str(&entry.blob_oid, "FixedIndexEntry.blob_oid")?;
            if !seen_paths.insert(entry.repo_path.as_str()) {
                return Err(AppError::invalid_input(format!(
                    "Duplicate stage 0 path '{}' in FixedIndexSnapshot",
                    entry.repo_path
                )));
            }
            let raw_path = decode_repo_path_bytes(&entry.repo_path)?;
            if raw_path.is_empty() || raw_path.contains(&0) {
                return Err(AppError::invalid_input(format!(
                    "Invalid repository path in FixedIndexSnapshot: '{}'",
                    entry.repo_path
                )));
            }
            payload.extend_from_slice(
                format!(
                    "{:06o} {} 0\t",
                    entry.mode,
                    entry.blob_oid.to_ascii_lowercase()
                )
                .as_bytes(),
            );
            payload.extend_from_slice(&raw_path);
            payload.push(0);
        }

        let input_path = isolation.temp_root().join("index-info.bin");
        let input_path_for_write = input_path.clone();
        let input_file = tokio::task::spawn_blocking(move || -> Result<fs::File, AppError> {
            fs::write(&input_path_for_write, &payload).map_err(|err| {
                AppError::io_error(format!(
                    "Failed to write temporary index-info payload {}: {err}",
                    input_path_for_write.display()
                ))
            })?;
            fs::File::open(&input_path_for_write).map_err(|err| {
                AppError::io_error(format!(
                    "Failed to open temporary index-info payload {}: {err}",
                    input_path_for_write.display()
                ))
            })
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining temporary index payload setup: {err}"
            ))
        })??;

        let update_args = [
            OsString::from("update-index"),
            OsString::from("-z"),
            OsString::from("--index-info"),
        ];
        let out_res = run_isolated_git_with_stdin_file(
            runner,
            isolation,
            &update_args,
            true,
            input_file,
            cancel,
            AI_CONTEXT_GIT_TIMEOUT,
        )
        .await;
        // 仅在受监督子进程确认彻底退出并回收后才删除临时载荷文件
        let _ = fs::remove_file(&input_path);
        let out = out_res?;
        ensure_git_success(
            &out,
            "git update-index -z --index-info failed while materializing temporary index",
        )?;
    }

    // 物化完成后使用同一套隔离环境运行只读 `git ls-files --stage -z`，校验临时索引与固定快照零偏差
    let ls_args = [
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
    ];
    let ls_out = run_isolated_git(
        runner,
        isolation,
        &ls_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &ls_out,
        "git ls-files --stage -z failed while verifying temporary index",
    )?;
    let actual_entries = parse_ls_files_stage_z(&ls_out.stdout)?;
    verify_materialized_index_entries(entries, &actual_entries)
}

/// 解析只读 `git ls-files --stage -z` 输出为不可变条目集合（用于临时索引物化后完整性校验）
fn parse_ls_files_stage_z(stdout: &[u8]) -> Result<Vec<FixedIndexEntry>, AppError> {
    let mut entries = Vec::new();
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            return Err(AppError::git_error(
                "Malformed git ls-files --stage -z record: missing tab separator",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let meta_bytes = &record[..tab_pos];
        let raw_path = &record[tab_pos + 1..];
        if raw_path.is_empty() {
            return Err(AppError::git_error(
                "Malformed git ls-files --stage -z record: empty path",
                None,
                None,
                None,
                None,
                None,
            ));
        }
        let meta_str = std::str::from_utf8(meta_bytes).map_err(|_| {
            AppError::git_error(
                "Malformed non-UTF-8 metadata in git ls-files --stage -z output",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let mut parts = meta_str.split_ascii_whitespace();
        let (Some(mode_str), Some(oid_str), Some(stage_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AppError::git_error(
                format!("Malformed git ls-files --stage -z metadata: '{meta_str}'"),
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let mode = u32::from_str_radix(mode_str, 8).map_err(|_| {
            AppError::git_error(
                format!("Invalid octal mode in git ls-files output: '{mode_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        validate_oid_str(oid_str, "git ls-files blob_oid")?;
        let stage = stage_str.parse::<u8>().map_err(|_| {
            AppError::git_error(
                format!("Invalid stage number in git ls-files output: '{stage_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        if stage > 3 {
            return Err(AppError::git_error(
                format!("Out-of-range stage number in git ls-files output: {stage}"),
                None,
                None,
                None,
                None,
                None,
            ));
        }
        entries.push(FixedIndexEntry {
            repo_path: encode_repo_path_bytes(raw_path),
            stage,
            mode,
            blob_oid: oid_str.to_ascii_lowercase(),
        });
    }
    Ok(entries)
}

/// 严格比对物化后的临时索引条目与预期快照条目（无多出、缺失、篡改或非零 stage 条目）
fn verify_materialized_index_entries(
    expected: &[FixedIndexEntry],
    actual: &[FixedIndexEntry],
) -> Result<(), AppError> {
    if actual.iter().any(|entry| entry.stage != 0) {
        return Err(AppError::repo_conflict(
            "Temporary AI index unexpectedly contains unmerged (non-zero stage) entries after materialization",
            None,
            None,
            None,
        ));
    }

    let mut expected_norm: Vec<(String, u8, u32, String)> = expected
        .iter()
        .map(|e| {
            (
                e.repo_path.clone(),
                e.stage,
                e.mode,
                e.blob_oid.to_ascii_lowercase(),
            )
        })
        .collect();
    expected_norm.sort();

    let mut actual_norm: Vec<(String, u8, u32, String)> = actual
        .iter()
        .map(|e| {
            (
                e.repo_path.clone(),
                e.stage,
                e.mode,
                e.blob_oid.to_ascii_lowercase(),
            )
        })
        .collect();
    actual_norm.sort();

    if actual_norm != expected_norm {
        let expected_set: BTreeSet<&(String, u8, u32, String)> = expected_norm.iter().collect();
        let actual_set: BTreeSet<&(String, u8, u32, String)> = actual_norm.iter().collect();
        let missing_count = expected_set.difference(&actual_set).count();
        let unexpected_count = actual_set.difference(&expected_set).count();
        let mut err = AppError::internal_error(format!(
            "Materialized temporary AI index verification failed: expected {} entry(s), got {} (missing={missing_count}, unexpected={unexpected_count})",
            expected_norm.len(),
            actual_norm.len()
        ));
        err.details = Some(serde_json::json!({
            "reason": "temp_index_verification_mismatch",
            "expectedCount": expected_norm.len(),
            "actualCount": actual_norm.len(),
            "missingCount": missing_count,
            "unexpectedCount": unexpected_count,
        }));
        return Err(err);
    }

    Ok(())
}

/// 受监督 stdin 子进程的 Drop 兜底守卫（异常提前 Drop 时立即终止输出读取任务并同步强杀整棵进程树）
struct SupervisedProcessGuard {
    tree: Option<ProcessTreeHandle>,
    stdout_abort: Option<tokio::task::AbortHandle>,
    stderr_abort: Option<tokio::task::AbortHandle>,
    completed_cleanly: bool,
}

impl Drop for SupervisedProcessGuard {
    fn drop(&mut self) {
        if self.completed_cleanly {
            return;
        }
        if let Some(handle) = self.stdout_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_abort.take() {
            handle.abort();
        }
        if let Some(mut tree) = self.tree.take() {
            tree.drop_kill_sync();
        }
    }
}

struct StreamDrainOutcome {
    timed_out: bool,
}

fn take_stream_sink_bytes(sink: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    let mut guard = sink
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

/// 将受监管子进程管道流异步排流至共享缓冲，严格区分真实 EOF 与读取异常/提前终止
fn read_tokio_stream_into<R: AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
    sink: Arc<Mutex<Vec<u8>>>,
    eof_flag: Arc<AtomicBool>,
    failed_flag: Arc<AtomicBool>,
) -> impl Future<Output = std::io::Result<()>> + Send {
    struct StreamAbortGuard {
        failed_flag: Arc<AtomicBool>,
        saw_eof: bool,
    }

    impl StreamAbortGuard {
        fn mark_eof(&mut self) {
            self.saw_eof = true;
        }
    }

    impl Drop for StreamAbortGuard {
        fn drop(&mut self) {
            if !self.saw_eof {
                self.failed_flag.store(true, Ordering::Release);
            }
        }
    }

    // 在进入 async 状态机前构造守卫，确保即便任务在首次 poll 前被 abort 也能置位失败标志
    let mut guard = StreamAbortGuard {
        failed_flag,
        saw_eof: false,
    };

    async move {
        let mut buf = [0u8; 8192];
        loop {
            let n = std::future::poll_fn(|cx| {
                let mut read_buf = tokio::io::ReadBuf::new(&mut buf);
                match std::pin::Pin::new(&mut reader).poll_read(cx, &mut read_buf) {
                    std::task::Poll::Ready(Ok(())) => {
                        std::task::Poll::Ready(Ok(read_buf.filled().len()))
                    }
                    std::task::Poll::Ready(Err(err)) => std::task::Poll::Ready(Err(err)),
                    std::task::Poll::Pending => std::task::Poll::Pending,
                }
            })
            .await;

            match n {
                Ok(0) => {
                    guard.mark_eof();
                    eof_flag.store(true, Ordering::Release);
                    break;
                }
                Ok(count) => {
                    let mut sink_guard = sink
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sink_guard.extend_from_slice(&buf[..count]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    guard.failed_flag.store(true, Ordering::Release);
                    return Err(err);
                }
            }
        }
        drop(guard);
        Ok(())
    }
}

async fn poll_stream_task(
    task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    deadline: tokio::time::Instant,
    abort_on_timeout: bool,
    is_eof: impl Fn() -> bool,
    mark_failed: impl Fn(),
) -> Result<bool, AppError> {
    let Some(handle) = task.as_mut() else {
        return Ok(false);
    };
    let timed_result = if handle.is_finished() {
        Ok(handle.await)
    } else {
        tokio::time::timeout_at(deadline, handle).await
    };
    match timed_result {
        Ok(joined) => {
            let _ = task.take();
            match joined {
                Ok(Ok(())) => {
                    if !is_eof() {
                        mark_failed();
                        return Err(AppError::io_error(
                            "Process stream reader exited without observing EOF",
                        ));
                    }
                    Ok(false)
                }
                Ok(Err(err)) => {
                    mark_failed();
                    Err(AppError::io_error(format!(
                        "Failed reading process stream: {err}"
                    )))
                }
                Err(join_err) if join_err.is_cancelled() => {
                    if !is_eof() {
                        mark_failed();
                    }
                    if abort_on_timeout {
                        Ok(false)
                    } else {
                        Err(AppError::io_error(
                            "Process stream reader was cancelled before observing EOF",
                        ))
                    }
                }
                Err(join_err) => {
                    if !is_eof() {
                        mark_failed();
                    }
                    Err(AppError::io_error(format!(
                        "Failed joining stream reader: {join_err}"
                    )))
                }
            }
        }
        Err(_) => {
            if abort_on_timeout {
                if let Some(h) = task.take() {
                    h.abort();
                    let _ = tokio::time::timeout(Duration::from_millis(50), h).await;
                }
                if !is_eof() {
                    mark_failed();
                }
            }
            Ok(true)
        }
    }
}

async fn drain_streams_bounded(
    stdout_task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    stderr_task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    pipe_monitor: &PipeEofMonitor,
    timeout: Duration,
    abort_on_timeout: bool,
) -> Result<StreamDrainOutcome, AppError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let res_out = poll_stream_task(
        stdout_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stdout_eof(),
        || pipe_monitor.mark_stdout_failed(),
    )
    .await;
    let res_err = poll_stream_task(
        stderr_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stderr_eof(),
        || pipe_monitor.mark_stderr_failed(),
    )
    .await;
    let out_timed_out = res_out?;
    let err_timed_out = res_err?;
    Ok(StreamDrainOutcome {
        timed_out: out_timed_out || err_timed_out,
    })
}

/// 在统一进程树监督下执行带隔离临时文件 stdin 的跨平台 `std::process::Command`：
/// - 注入双因子进程树令牌并挂载 `ProcessTreeHandle`（POSIX 独立进程组 / Windows Job Object）；
/// - 独立异步任务排流 stdout/stderr 并由 `PipeEofMonitor` 严格追踪 EOF；
/// - 取消或超时后完整终止整棵进程树、等待子进程彻底退出（`child.wait().await`）并回收输出任务，确认退出后才返回。
async fn run_supervised_std_command_with_stdin_file(
    mut std_cmd: std::process::Command,
    stdin_file: fs::File,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(CommandOutput {
            status_code: None,
            success: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cancelled: true,
            timed_out: false,
            stream_drain_timed_out: false,
        });
    }

    let program_label = std_cmd.get_program().to_string_lossy().into_owned();
    platform::strip_unconfigured_inherited_git_env(&mut std_cmd);
    let mut tree = ProcessTreeHandle::prepare(&mut std_cmd);

    let mut tokio_cmd = tokio::process::Command::from(std_cmd);
    tokio_cmd
        .kill_on_drop(true)
        .stdin(Stdio::from(stdin_file))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = tokio_cmd.spawn().map_err(|err| {
        AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
    })?;
    drop(tokio_cmd);

    if let Some(pid) = child.id() {
        tree.attach_pid(pid);
    }

    let stdout_sink = Arc::new(Mutex::new(Vec::new()));
    let stderr_sink = Arc::new(Mutex::new(Vec::new()));
    let pipe_monitor = PipeEofMonitor::new(true, true);

    let mut stdout_task = child.stdout.take().map(|stream| {
        tokio::spawn(read_tokio_stream_into(
            stream,
            Arc::clone(&stdout_sink),
            pipe_monitor.stdout_flag(),
            pipe_monitor.stdout_failed_flag(),
        ))
    });
    if stdout_task.is_none() {
        pipe_monitor.mark_stdout_eof();
    }

    let mut stderr_task = child.stderr.take().map(|stream| {
        tokio::spawn(read_tokio_stream_into(
            stream,
            Arc::clone(&stderr_sink),
            pipe_monitor.stderr_flag(),
            pipe_monitor.stderr_failed_flag(),
        ))
    });
    if stderr_task.is_none() {
        pipe_monitor.mark_stderr_eof();
    }

    tree.set_pipe_eof_monitor(pipe_monitor.clone());

    let mut guard = SupervisedProcessGuard {
        tree: Some(tree),
        stdout_abort: stdout_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        stderr_abort: stderr_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        completed_cleanly: false,
    };

    let deadline = tokio::time::Instant::now() + timeout;
    let mut cancelled = false;
    let mut timed_out = false;
    let mut stream_drain_timed_out = false;
    let mut status_opt: Option<std::process::ExitStatus> = None;

    let wait_outcome = {
        let mut cancel_fut = std::pin::pin!(async {
            match cancel {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
        let mut wait_fut = std::pin::pin!(async {
            if let Some(tree_handle) = guard.tree.as_mut() {
                tree_handle.wait_tokio_child(&mut child).await
            } else {
                child.wait().await
            }
        });

        std::future::poll_fn(|cx| {
            if cancel_fut.as_mut().poll(cx).is_ready() {
                cancelled = true;
                return std::task::Poll::Ready(None);
            }
            if timeout_fut.as_mut().poll(cx).is_ready() {
                timed_out = true;
                return std::task::Poll::Ready(None);
            }
            if let std::task::Poll::Ready(res) = wait_fut.as_mut().poll(cx) {
                return std::task::Poll::Ready(Some(res));
            }
            std::task::Poll::Pending
        })
        .await
    };

    if let Some(res) = wait_outcome {
        let status = res.map_err(|err| {
            AppError::io_error(format!(
                "Failed waiting for process '{program_label}': {err}"
            ))
        })?;
        status_opt = Some(status);

        let drain_res = {
            let mut cancel_fut = std::pin::pin!(async {
                match cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
            let mut drain_fut = std::pin::pin!(drain_streams_bounded(
                &mut stdout_task,
                &mut stderr_task,
                &pipe_monitor,
                PIPE_DRAIN_TIMEOUT,
                false,
            ));

            std::future::poll_fn(|cx| {
                if cancel_fut.as_mut().poll(cx).is_ready() {
                    cancelled = true;
                    return std::task::Poll::Ready(Ok(StreamDrainOutcome { timed_out: false }));
                }
                if timeout_fut.as_mut().poll(cx).is_ready() {
                    timed_out = true;
                    return std::task::Poll::Ready(Ok(StreamDrainOutcome { timed_out: false }));
                }
                drain_fut.as_mut().poll(cx)
            })
            .await
        };
        let drain_outcome = drain_res?;
        if drain_outcome.timed_out {
            stream_drain_timed_out = true;
            timed_out = true;
        }
    }

    if cancelled || timed_out || stream_drain_timed_out {
        if status_opt.is_none() {
            if let Some(tree_handle) = guard.tree.as_mut() {
                if let Ok(Some(exit_status)) = tree_handle.try_wait_tokio_child(&mut child) {
                    status_opt = Some(exit_status);
                }
            } else if let Ok(Some(exit_status)) = child.try_wait() {
                status_opt = Some(exit_status);
            }
        }
        let root_exited_early = status_opt.is_some();
        let term_outcome = if let Some(tree_handle) = guard.tree.as_mut() {
            tree_handle
                .terminate_tree_async(
                    root_exited_early,
                    PROCESS_TERM_GRACE,
                    POST_KILL_CONFIRM_TIMEOUT,
                    || {
                        if status_opt.is_none() {
                            if let Ok(Some(exit_status)) = child.try_wait() {
                                status_opt = Some(exit_status);
                            }
                        }
                    },
                )
                .await
        } else {
            TerminationOutcome::ConfirmedExited
        };

        match term_outcome {
            TerminationOutcome::ConfirmedExited => {}
            TerminationOutcome::TerminationFailed(detail)
            | TerminationOutcome::ExitUnconfirmed(detail) => {
                let _ = child.start_kill();
                if status_opt.is_none() {
                    let _ = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                        if let Some(tree_handle) = guard.tree.as_mut() {
                            tree_handle.wait_tokio_child(&mut child).await
                        } else {
                            child.wait().await
                        }
                    })
                    .await;
                }
                if let Some(handle) = stdout_task.take() {
                    handle.abort();
                    let _ = tokio::time::timeout(Duration::from_millis(50), handle).await;
                    if !pipe_monitor.is_stdout_eof() {
                        pipe_monitor.mark_stdout_failed();
                    }
                }
                if let Some(handle) = stderr_task.take() {
                    handle.abort();
                    let _ = tokio::time::timeout(Duration::from_millis(50), handle).await;
                    if !pipe_monitor.is_stderr_eof() {
                        pipe_monitor.mark_stderr_failed();
                    }
                }
                guard.completed_cleanly = true;
                return Err(AppError::io_error(format!(
                    "Failed to terminate process tree for '{program_label}': {detail}"
                )));
            }
        }

        if status_opt.is_none() {
            if let Ok(Ok(status)) = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                if let Some(tree_handle) = guard.tree.as_mut() {
                    tree_handle.wait_tokio_child(&mut child).await
                } else {
                    child.wait().await
                }
            })
            .await
            {
                status_opt = Some(status);
            }
        }
        let post_drain = drain_streams_bounded(
            &mut stdout_task,
            &mut stderr_task,
            &pipe_monitor,
            PIPE_DRAIN_TIMEOUT,
            true,
        )
        .await?;
        if post_drain.timed_out {
            stream_drain_timed_out = true;
            timed_out = true;
        }
    }

    if pipe_monitor.has_read_failure() {
        guard.completed_cleanly = true;
        return Err(AppError::io_error(format!(
            "Pipe read failure prevented verifying EOF for '{program_label}' (stdout_failed={}, stderr_failed={})",
            pipe_monitor.is_stdout_failed(),
            pipe_monitor.is_stderr_failed()
        )));
    }

    guard.completed_cleanly = true;

    let stdout_bytes = take_stream_sink_bytes(&stdout_sink);
    let stderr_bytes = take_stream_sink_bytes(&stderr_sink);
    let success = !cancelled
        && !timed_out
        && !stream_drain_timed_out
        && status_opt.is_some_and(|s| s.success());

    Ok(CommandOutput {
        status_code: status_opt.and_then(|s| s.code()),
        success,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        cancelled,
        timed_out,
        stream_drain_timed_out,
    })
}

/// 通过 `ProcessRunner` 在全隔离环境内执行无 stdin 的只读 Git 子命令
async fn run_isolated_git(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    subcommand_args: &[OsString],
    use_temp_index: bool,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let cmd = isolation.build_git_command(runner, subcommand_args, use_temp_index);
    runner.run_command(cmd, cancel, Some(timeout)).await
}

/// 在全隔离环境内通过受监督执行器运行带隔离临时文件 stdin 的 Git 子命令
async fn run_isolated_git_with_stdin_file(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    subcommand_args: &[OsString],
    use_temp_index: bool,
    stdin_file: fs::File,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let cmd = isolation.build_git_command(runner, subcommand_args, use_temp_index);
    run_supervised_std_command_with_stdin_file(cmd, stdin_file, cancel, timeout).await
}

/// 可选拉取当前仓库近期提交 subject（关闭或 Unborn 仓库时返回空数组且不报错，复用统一隔离环境）
async fn fetch_recent_commit_titles(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    fixed: &FixedIndexSnapshot,
    options: &AiContextOptions,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<String>, AppError> {
    if !options.include_recent_titles || options.recent_title_limit == 0 {
        return Ok(Vec::new());
    }
    if fixed.head_kind == HeadKind::Unborn {
        return Ok(Vec::new());
    }
    let Some(head_oid) = fixed.head_oid.as_deref() else {
        return Ok(Vec::new());
    };

    check_cancelled(
        cancel,
        "AI commit context cancelled before fetching recent commit titles",
    )?;

    let log_args = [
        OsString::from("log"),
        OsString::from("-n"),
        OsString::from(options.recent_title_limit.to_string()),
        OsString::from("--format=%s%x00"),
        OsString::from(head_oid),
    ];
    let log_out = run_isolated_git(
        runner,
        isolation,
        &log_args,
        false,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    if log_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "AI commit context cancelled while reading recent commit titles",
            None,
            None,
        ));
    }
    if !log_out.success {
        return Err(log_out.to_git_error(
            "git log failed while reading recent commit titles for AI context",
            None,
        ));
    }

    let mut titles = Vec::new();
    for raw_record in log_out.stdout.split(|&b| b == 0) {
        let text = String::from_utf8_lossy(raw_record);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            titles.push(trimmed.to_string());
        }
        if titles.len() >= options.recent_title_limit {
            break;
        }
    }
    Ok(titles)
}

/// 构造空暂存范围结构化 `InvalidInput` 错误（包含 `"reason": "empty_staged_scope"`）
fn build_empty_staged_scope_error(commit_mode: AiCommitMode, base_ref_label: &str) -> AppError {
    let mut err = AppError::invalid_input(
        "No staged changes found in commit scope; stage changes before generating commit context",
    );
    err.details = Some(serde_json::json!({
        "reason": "empty_staged_scope",
        "commitMode": match commit_mode {
            AiCommitMode::Normal => "normal",
            AiCommitMode::Amend => "amend",
        },
        "baseRefLabel": base_ref_label,
    }));
    err
}

/// 统一校验 Git 只读命令是否成功或被取消（缺失对象时明确识别为 `StaleState`）
fn ensure_git_success(output: &CommandOutput, context: &str) -> Result<(), AppError> {
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            format!("{context}: operation cancelled"),
            None,
            None,
        ));
    }
    if output.success {
        return Ok(());
    }
    let stderr_lower = output.stderr_lossy().to_ascii_lowercase();
    if stderr_lower.contains("bad object")
        || stderr_lower.contains("unable to read sha1 file")
        || stderr_lower.contains("unable to read object")
        || stderr_lower.contains("invalid object")
    {
        return Err(AppError::stale_state(
            format!("{context}: {}", output.sanitized_stderr()),
            None,
            None,
            None,
        ));
    }
    Err(output.to_git_error(context, None))
}

fn check_cancelled(cancel: Option<&CancellationToken>, message: &str) -> Result<(), AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(None, message, None, None));
    }
    Ok(())
}

fn validate_oid_str(oid: &str, label: &str) -> Result<(), AppError> {
    let bytes = oid.as_bytes();
    if matches!(bytes.len(), 40 | 64) && bytes.iter().all(u8::is_ascii_hexdigit) {
        Ok(())
    } else {
        Err(AppError::invalid_input(format!(
            "Invalid Git OID for {label}: expected 40-char SHA-1 or 64-char SHA-256 hex"
        )))
    }
}

/// 判断仓库是否使用 `extensions.objectFormat = sha256` 对象格式
fn is_sha256_repo(git_dir: &Path, common_dir: &Path) -> bool {
    config_uses_sha256_objects(common_dir)
        || (git_dir != common_dir && config_uses_sha256_objects(git_dir))
}

fn config_uses_sha256_objects(dir: &Path) -> bool {
    let Ok(bytes) = fs::read(dir.join("config")) else {
        return false;
    };
    let mut in_extensions = false;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            if let Some(close) = line.iter().position(|&b| b == b']') {
                in_extensions =
                    trim_ascii_bytes(&line[1..close]).eq_ignore_ascii_case(b"extensions");
            } else {
                in_extensions = false;
            }
            continue;
        }
        if !in_extensions {
            continue;
        }
        if let Some(eq) = line.iter().position(|&b| b == b'=') {
            let key = trim_ascii_bytes(&line[..eq]);
            if key.eq_ignore_ascii_case(b"objectformat") {
                let raw_val = &line[eq + 1..];
                let val_part = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                if trim_ascii_bytes(val_part).eq_ignore_ascii_case(b"sha256") {
                    return true;
                }
            }
        }
    }
    false
}

fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

/// `--name-status -z` 解析出的原始单条变更记录
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawNameStatusEntry {
    repo_path: String,
    kind: AiFileChangeKind,
    old_path: Option<String>,
    similarity: Option<u8>,
}

/// 解析 `git diff --cached -M -C --name-status -z` 原始字节输出
fn parse_name_status_z(stdout: &[u8]) -> Result<Vec<RawNameStatusEntry>, AppError> {
    let mut entries = Vec::new();
    let mut tokens = stdout.split(|&b| b == 0);

    while let Some(status_bytes) = tokens.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status_str = std::str::from_utf8(status_bytes).map_err(|_| {
            AppError::git_error(
                "Malformed non-UTF-8 status token in git diff --name-status -z",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let first_byte = status_bytes[0];
        match first_byte {
            b'R' | b'C' => {
                // `git diff --name-status -z` 重命名/复制格式为 `<status>\0<old_path>\0<new_path>\0`
                let raw_old = tokens.next().ok_or_else(|| {
                    AppError::git_error(
                        "Truncated old_path in git diff --name-status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                let raw_new = tokens.next().ok_or_else(|| {
                    AppError::git_error(
                        "Truncated new_path in git diff --name-status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                if raw_old.is_empty() || raw_new.is_empty() {
                    return Err(AppError::git_error(
                        "Empty path in rename/copy git diff --name-status -z record",
                        None,
                        None,
                        None,
                        None,
                        None,
                    ));
                }
                let similarity = status_str[1..].parse::<u8>().ok();
                let old_encoded = encode_repo_path_bytes(raw_old);
                let new_encoded = encode_repo_path_bytes(raw_new);
                let kind = if first_byte == b'R' {
                    AiFileChangeKind::Renamed {
                        old_path: old_encoded.clone(),
                    }
                } else {
                    AiFileChangeKind::Copied {
                        old_path: old_encoded.clone(),
                    }
                };
                entries.push(RawNameStatusEntry {
                    repo_path: new_encoded,
                    kind,
                    old_path: Some(old_encoded),
                    similarity,
                });
            }
            b'A' | b'M' | b'D' | b'T' => {
                let raw_path = tokens.next().ok_or_else(|| {
                    AppError::git_error(
                        "Truncated path in git diff --name-status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                if raw_path.is_empty() {
                    return Err(AppError::git_error(
                        "Empty path in git diff --name-status -z record",
                        None,
                        None,
                        None,
                        None,
                        None,
                    ));
                }
                let kind = match first_byte {
                    b'A' => AiFileChangeKind::Added,
                    b'D' => AiFileChangeKind::Deleted,
                    b'T' => AiFileChangeKind::TypeChanged,
                    _ => AiFileChangeKind::Modified,
                };
                entries.push(RawNameStatusEntry {
                    repo_path: encode_repo_path_bytes(raw_path),
                    kind,
                    old_path: None,
                    similarity: None,
                });
            }
            b'U' => {
                let raw_path = tokens.next().ok_or_else(|| {
                    AppError::git_error(
                        "Truncated unmerged path in git diff --name-status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                let encoded_path = encode_repo_path_bytes(raw_path);
                let mut err = AppError::repo_conflict(
                    format!(
                        "Unmerged conflict entry '{encoded_path}' found in staged diff; resolve conflicts before generating AI commit context"
                    ),
                    None,
                    None,
                    None,
                );
                err.details = Some(serde_json::json!({
                    "reason": "unresolved_conflicts",
                    "conflictedPaths": [encoded_path],
                }));
                return Err(err);
            }
            other => {
                return Err(AppError::git_error(
                    format!("Unrecognized git diff --name-status code: 0x{other:02x}"),
                    None,
                    None,
                    None,
                    None,
                    None,
                ));
            }
        }
    }

    Ok(entries)
}

/// `--numstat -z` 单条统计记录
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NumstatMetrics {
    additions: Option<usize>,
    deletions: Option<usize>,
    is_binary: bool,
}

/// 解析 `git diff --cached -M -C --numstat -z` 输出：
/// - 普通记录：`<add>\t<del>\t<path>\0`
/// - 重命名/复制记录：`<add>\t<del>\t\0<old_path>\0<new_path>\0`
fn parse_numstat_z(stdout: &[u8]) -> Result<BTreeMap<String, NumstatMetrics>, AppError> {
    let mut map = BTreeMap::new();
    let mut tokens = stdout.split(|&b| b == 0);

    while let Some(record) = tokens.next() {
        if record.is_empty() {
            continue;
        }
        let first_tab = record.iter().position(|&b| b == b'\t').ok_or_else(|| {
            AppError::git_error(
                "Malformed git diff --numstat -z record: missing first tab",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let rest_after_first = &record[first_tab + 1..];
        let second_tab_rel = rest_after_first
            .iter()
            .position(|&b| b == b'\t')
            .ok_or_else(|| {
                AppError::git_error(
                    "Malformed git diff --numstat -z record: missing second tab",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?;

        let added_bytes = &record[..first_tab];
        let deleted_bytes = &rest_after_first[..second_tab_rel];
        let inline_path = &rest_after_first[second_tab_rel + 1..];

        let raw_target_path = if inline_path.is_empty() {
            // 重命名/复制记录紧随 `<old_path>\0<new_path>\0`
            let _old_path = tokens.next().ok_or_else(|| {
                AppError::git_error(
                    "Truncated rename old_path in git diff --numstat -z",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?;
            tokens.next().ok_or_else(|| {
                AppError::git_error(
                    "Truncated rename new_path in git diff --numstat -z",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?
        } else {
            inline_path
        };

        let metrics = if added_bytes == b"-" && deleted_bytes == b"-" {
            NumstatMetrics {
                additions: None,
                deletions: None,
                is_binary: true,
            }
        } else {
            let added = std::str::from_utf8(added_bytes)
                .ok()
                .and_then(|s| s.parse::<usize>().ok());
            let deleted = std::str::from_utf8(deleted_bytes)
                .ok()
                .and_then(|s| s.parse::<usize>().ok());
            NumstatMetrics {
                additions: added,
                deletions: deleted,
                is_binary: false,
            }
        };

        map.insert(encode_repo_path_bytes(raw_target_path), metrics);
    }

    Ok(map)
}

/// 合并 `--name-status` 与 `--numstat` 生成完整的单文件变更摘要列表
fn merge_file_summaries(
    statuses: &[RawNameStatusEntry],
    numstat: &BTreeMap<String, NumstatMetrics>,
) -> Vec<AiContextFileSummary> {
    statuses
        .iter()
        .map(|entry| {
            let metrics = numstat
                .get(&entry.repo_path)
                .copied()
                .unwrap_or(NumstatMetrics {
                    additions: None,
                    deletions: None,
                    is_binary: false,
                });
            // 对于新增或修改的二进制文件，将变更类型归类为 `Binary`；
            // 对于重命名/复制/删除/类型变更保留结构化类型并同步标记 `is_binary = true`
            let kind = if metrics.is_binary
                && matches!(
                    entry.kind,
                    AiFileChangeKind::Added | AiFileChangeKind::Modified
                ) {
                AiFileChangeKind::Binary
            } else {
                entry.kind.clone()
            };
            AiContextFileSummary {
                repo_path: entry.repo_path.clone(),
                kind,
                additions: metrics.additions,
                deletions: metrics.deletions,
                is_binary: metrics.is_binary,
                old_path: entry.old_path.clone(),
                similarity: entry.similarity,
            }
        })
        .collect()
}

/// 解析后的单文件 Diff 结构（按文件头与独立 Hunk 分层）
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedFileDiff {
    repo_path: String,
    header: String,
    is_binary: bool,
    hunks: Vec<String>,
}

/// 将 `git diff --cached -M -C -U3` 输出切分为按文件与 Hunk 分层的结构，并同步校准二进制标记
fn parse_unified_diff_sections(
    diff_text: &str,
    summaries: &mut [AiContextFileSummary],
) -> Vec<ParsedFileDiff> {
    let mut raw_blocks: Vec<String> = Vec::new();
    let mut current = String::new();

    for line in diff_text.split_inclusive('\n') {
        if line.starts_with("diff --git ") && !current.is_empty() {
            raw_blocks.push(std::mem::take(&mut current));
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        raw_blocks.push(current);
    }

    let known_paths: HashSet<String> = summaries.iter().map(|s| s.repo_path.clone()).collect();
    let summary_index_by_path: HashMap<String, usize> = summaries
        .iter()
        .enumerate()
        .map(|(idx, s)| (s.repo_path.clone(), idx))
        .collect();
    let mut matched_summary_indices: HashSet<usize> = HashSet::new();

    let mut sections = Vec::with_capacity(raw_blocks.len());
    for (block_idx, block) in raw_blocks.into_iter().enumerate() {
        let mut header = String::new();
        let mut hunks: Vec<String> = Vec::new();
        let mut current_hunk: Option<String> = None;
        let mut block_is_binary = false;

        for line in block.split_inclusive('\n') {
            if line.starts_with("@@ ") {
                if let Some(prev) = current_hunk.replace(String::from(line)) {
                    hunks.push(prev);
                }
            } else if let Some(hunk_buf) = current_hunk.as_mut() {
                hunk_buf.push_str(line);
            } else {
                if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
                    block_is_binary = true;
                }
                header.push_str(line);
            }
        }
        if let Some(last_hunk) = current_hunk {
            hunks.push(last_hunk);
        }

        // 优先从 Diff 头精准提取目标路径，无法直接命中时按相同文件顺序兜底关联
        let extracted_path = extract_path_from_diff_header(&header, &known_paths);
        let summary_idx = extracted_path
            .as_deref()
            .and_then(|p| summary_index_by_path.get(p).copied())
            .or_else(|| {
                if block_idx < summaries.len() && !matched_summary_indices.contains(&block_idx) {
                    Some(block_idx)
                } else {
                    None
                }
            });

        let resolved_path = if let Some(idx) = summary_idx {
            matched_summary_indices.insert(idx);
            let summary = &mut summaries[idx];
            if block_is_binary {
                summary.is_binary = true;
                summary.additions = None;
                summary.deletions = None;
                if matches!(
                    summary.kind,
                    AiFileChangeKind::Added | AiFileChangeKind::Modified
                ) {
                    summary.kind = AiFileChangeKind::Binary;
                }
            }
            block_is_binary |= summary.is_binary;
            summary.repo_path.clone()
        } else {
            extracted_path.unwrap_or_else(|| format!("file_{block_idx}"))
        };

        sections.push(ParsedFileDiff {
            repo_path: resolved_path,
            header,
            is_binary: block_is_binary,
            hunks,
        });
    }

    sections
}

/// 从单个文件的 Unified Diff 头中解析目标仓库相对路径
fn extract_path_from_diff_header(header: &str, known_paths: &HashSet<String>) -> Option<String> {
    let mut plus_path: Option<String> = None;
    let mut minus_path: Option<String> = None;
    let mut first_line: Option<&str> = None;

    for raw_line in header.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if first_line.is_none() {
            first_line = Some(line);
        }
        if let Some(target) = line.strip_prefix("rename to ") {
            return Some(target.to_string());
        }
        if let Some(target) = line.strip_prefix("copy to ") {
            return Some(target.to_string());
        }
        if let Some(raw_plus) = line.strip_prefix("+++ b/") {
            let normalized = normalize_diff_header_path(raw_plus, known_paths);
            plus_path = Some(normalized);
        } else if let Some(raw_minus) = line.strip_prefix("--- a/") {
            let normalized = normalize_diff_header_path(raw_minus, known_paths);
            minus_path = Some(normalized);
        }
    }

    if plus_path.is_some() {
        return plus_path;
    }
    if minus_path.is_some() {
        return minus_path;
    }

    if let Some(diff_line) = first_line.and_then(|l| l.strip_prefix("diff --git a/")) {
        // 对称路径 `diff --git a/<p> b/<p>` 可精确还原含空格路径
        if diff_line.len() >= 5 && (diff_line.len() - 3).is_multiple_of(2) {
            let half = (diff_line.len() - 3) / 2;
            if diff_line.is_char_boundary(half)
                && diff_line.is_char_boundary(half + 3)
                && &diff_line[half..half + 3] == " b/"
                && diff_line[..half] == diff_line[half + 3..]
            {
                return Some(diff_line[..half].to_string());
            }
        }
        for known in known_paths {
            let suffix = format!(" b/{known}");
            if diff_line.ends_with(&suffix) {
                return Some(known.clone());
            }
        }
        if let Some(pos) = diff_line.rfind(" b/") {
            return Some(diff_line[pos + 3..].to_string());
        }
    }

    None
}

fn normalize_diff_header_path(raw: &str, known_paths: &HashSet<String>) -> String {
    if known_paths.contains(raw) {
        return raw.to_string();
    }
    if let Some(trimmed) = raw
        .strip_suffix('\t')
        .filter(|candidate| known_paths.contains(*candidate))
    {
        return trimmed.to_string();
    }
    raw.trim_end_matches('\t').to_string()
}

/// 均衡预算裁剪后的最终文本产物
struct BudgetedPrompt {
    diff_body: String,
    prompt_text: String,
    total_chars: usize,
    truncated: bool,
}

/// 组装包含全量文件清单、`--stat` 摘要、可选近期标题与均衡裁剪 Diff 的最终提示文本
fn build_budgeted_prompt(
    options: &AiContextOptions,
    base_scope: &ResolvedBaseScope,
    files: &[AiContextFileSummary],
    recent_commit_titles: &[String],
    stat_summary: &str,
    sections: &[ParsedFileDiff],
) -> BudgetedPrompt {
    let char_budget = options.char_budget;
    if char_budget == 0 {
        return BudgetedPrompt {
            diff_body: String::new(),
            prompt_text: String::new(),
            total_chars: 0,
            truncated: true,
        };
    }

    // 1. 构造固定元数据段落（模式、基线、近期标题、全量文件变更清单、`--stat` 摘要）
    let mode_label = match options.commit_mode {
        AiCommitMode::Normal => "normal",
        AiCommitMode::Amend => "amend",
    };
    let short_base = &base_scope.base_oid[..base_scope.base_oid.len().min(12)];
    let header_section = format!(
        "# Commit Context\nMode: {mode_label} (base: {} {short_base})\n",
        base_scope.base_ref_label
    );

    let recent_section = if recent_commit_titles.is_empty() {
        String::new()
    } else {
        let mut s = String::from("\n## Recent Commit Titles\n");
        for title in recent_commit_titles {
            s.push_str("- ");
            s.push_str(title);
            s.push('\n');
        }
        s
    };

    let mut files_section = format!("\n## Changed Files ({})\n", files.len());
    for file in files {
        files_section.push_str(&format_file_summary_line(file));
        files_section.push('\n');
    }

    let stat_section = if stat_summary.is_empty() {
        String::new()
    } else {
        format!("\n## Diff Stat\n{stat_summary}\n")
    };

    let diff_heading = "\n## Diff\n";

    // 2. 构造完整前缀；仅当极端小预算连前缀都装不下时，优先保留头部与文件清单并明确标注截断
    let full_prefix = format!("{header_section}{recent_section}{files_section}{stat_section}");
    let full_prefix_with_heading_chars = full_prefix.chars().count() + diff_heading.chars().count();

    if full_prefix_with_heading_chars >= char_budget {
        let truncated_prompt = build_tight_prefix_only(
            &header_section,
            &recent_section,
            &files_section,
            &stat_section,
            char_budget,
        );
        let total_chars = truncated_prompt.chars().count();
        return BudgetedPrompt {
            diff_body: String::new(),
            prompt_text: truncated_prompt,
            total_chars,
            truncated: true,
        };
    }

    let diff_budget = char_budget.saturating_sub(full_prefix_with_heading_chars);

    // 3. 将每个文件段规范化为可分配单元（二进制文件仅保留统计摘要，不输出补丁正文）
    let mut render_items: Vec<DiffRenderItem> = Vec::with_capacity(sections.len());
    for section in sections {
        if section.is_binary {
            let line = format!(
                "[binary] {} (binary file changed; diff omitted)",
                section.repo_path
            );
            render_items.push(DiffRenderItem::BinarySummary { line });
        } else {
            let full_text = render_full_text_section(section);
            render_items.push(DiffRenderItem::TextFile {
                repo_path: section.repo_path.clone(),
                header: section.header.clone(),
                hunks: section.hunks.clone(),
                full_chars: full_text.chars().count(),
                full_text,
            });
        }
    }

    // 4. 快速路径：全部 Diff 正文未超预算，原样完整输出
    let full_diff_body = join_render_items_full(&render_items);
    let full_diff_chars = full_diff_body.chars().count();
    if full_diff_chars <= diff_budget {
        let prompt_text = format!("{full_prefix}{diff_heading}{full_diff_body}");
        let total_chars = prompt_text.chars().count();
        return BudgetedPrompt {
            diff_body: full_diff_body,
            prompt_text,
            total_chars,
            truncated: false,
        };
    }

    // 5. 超预算路径：采用两层 Max-Min Fair Share（文件层 Water-Filling + 文件内 Hunk 层均衡分配）
    //    确保超大单文件/锁文件绝不饿死其他文件，且文件内前部大 Hunk 不饿死后部 Hunk
    let footer_note = format!("\n... [diff truncated to fit {char_budget} char budget]");
    let footer_chars = footer_note.chars().count();

    let diff_body = if diff_budget <= footer_chars + 16 {
        truncate_chars_with_ellipsis(&full_diff_body, diff_budget)
    } else {
        let body_budget = diff_budget.saturating_sub(footer_chars);
        let mut combined = render_balanced_diff(&render_items, body_budget);
        combined.push_str(&footer_note);
        combined
    };

    let mut prompt_text = format!("{full_prefix}{diff_heading}{diff_body}");
    if prompt_text.chars().count() > char_budget {
        prompt_text = truncate_chars_exact(&prompt_text, char_budget);
    }
    let total_chars = prompt_text.chars().count();

    BudgetedPrompt {
        diff_body,
        prompt_text,
        total_chars,
        truncated: true,
    }
}

/// 格式化全量文件清单中的单行摘要
fn format_file_summary_line(file: &AiContextFileSummary) -> String {
    let tag = match &file.kind {
        AiFileChangeKind::Added => "A",
        AiFileChangeKind::Modified => "M",
        AiFileChangeKind::Deleted => "D",
        AiFileChangeKind::Renamed { .. } => "R",
        AiFileChangeKind::Copied { .. } => "C",
        AiFileChangeKind::TypeChanged => "T",
        AiFileChangeKind::Binary => "B",
    };
    let path_desc = match (&file.kind, file.old_path.as_deref()) {
        (AiFileChangeKind::Renamed { old_path }, _)
        | (AiFileChangeKind::Copied { old_path }, _) => {
            format!("{old_path} -> {}", file.repo_path)
        }
        (_, Some(old_path)) => format!("{old_path} -> {}", file.repo_path),
        _ => file.repo_path.clone(),
    };
    let stats_desc = if file.is_binary {
        "(binary)".to_string()
    } else {
        match (file.additions, file.deletions) {
            (Some(add), Some(del)) => format!("(+{add}/-{del})"),
            _ => "(metadata)".to_string(),
        }
    };
    format!("- [{tag}] {path_desc} {stats_desc}")
}

/// 极小预算场景下仅保留头部、清单和必要截断标注，确保不超 `char_budget`
fn build_tight_prefix_only(
    header_section: &str,
    recent_section: &str,
    files_section: &str,
    stat_section: &str,
    char_budget: usize,
) -> String {
    let notice = "\n... [context truncated to fit char budget]";
    let notice_chars = notice.chars().count();
    let candidate = format!("{header_section}{files_section}{stat_section}{recent_section}");
    if char_budget <= notice_chars {
        return truncate_chars_exact(&candidate, char_budget);
    }
    let body_limit = char_budget - notice_chars;
    let mut out = truncate_chars_exact(&candidate, body_limit);
    out.push_str(notice);
    out
}

enum DiffRenderItem {
    BinarySummary {
        line: String,
    },
    TextFile {
        repo_path: String,
        header: String,
        hunks: Vec<String>,
        full_text: String,
        full_chars: usize,
    },
}

fn render_full_text_section(section: &ParsedFileDiff) -> String {
    let mut out = String::with_capacity(
        section.header.len() + section.hunks.iter().map(String::len).sum::<usize>(),
    );
    out.push_str(&section.header);
    for hunk in &section.hunks {
        out.push_str(hunk);
    }
    out.trim_end_matches('\n').to_string()
}

fn join_render_items_full(items: &[DiffRenderItem]) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(items.len());
    for item in items {
        match item {
            DiffRenderItem::BinarySummary { line } => parts.push(line.as_str()),
            DiffRenderItem::TextFile { full_text, .. } => {
                if !full_text.is_empty() {
                    parts.push(full_text.as_str());
                }
            }
        }
    }
    parts.join("\n")
}

/// 两层均衡预算分配渲染 Diff 正文：
/// - 第一层（文件级 Water-Filling）：小文件完整保留，大文件平分剩余预算，绝不饿死小文件；
/// - 第二层（文件内 Hunk 级 Water-Filling）：大文件内部按 Hunk 均分预算，前部巨型 Hunk 不饿死后部 Hunk。
fn render_balanced_diff(items: &[DiffRenderItem], body_budget: usize) -> String {
    if items.is_empty() || body_budget == 0 {
        return String::new();
    }

    // 为文件间分隔换行预留精确字符数
    let sep_chars = items.len().saturating_sub(1);
    let usable_budget = body_budget.saturating_sub(sep_chars);
    if usable_budget == 0 {
        return String::new();
    }

    let demands: Vec<usize> = items
        .iter()
        .map(|item| match item {
            DiffRenderItem::BinarySummary { line } => line.chars().count(),
            DiffRenderItem::TextFile { full_chars, .. } => *full_chars,
        })
        .collect();

    let file_budgets = water_fill_budgets(&demands, usable_budget);

    let mut rendered_parts = Vec::with_capacity(items.len());
    for (item, &cap) in items.iter().zip(&file_budgets) {
        if cap == 0 {
            continue;
        }
        match item {
            DiffRenderItem::BinarySummary { line } => {
                if line.chars().count() <= cap {
                    rendered_parts.push(line.clone());
                } else {
                    rendered_parts.push(truncate_chars_with_ellipsis(line, cap));
                }
            }
            DiffRenderItem::TextFile {
                repo_path,
                header,
                hunks,
                full_text,
                full_chars,
            } => {
                if *full_chars <= cap {
                    rendered_parts.push(full_text.clone());
                } else {
                    let trimmed = render_single_file_within_budget(repo_path, header, hunks, cap);
                    if !trimmed.is_empty() {
                        rendered_parts.push(trimmed);
                    }
                }
            }
        }
    }

    rendered_parts.join("\n")
}

/// 在单文件字符预算 `file_budget` 内对其多个 Hunk 执行均衡分配与行边界安全截断
fn render_single_file_within_budget(
    repo_path: &str,
    header: &str,
    hunks: &[String],
    file_budget: usize,
) -> String {
    if file_budget == 0 {
        return String::new();
    }

    let clean_header = header.trim_end_matches('\n');
    let header_chars = clean_header.chars().count();

    if hunks.is_empty() {
        return truncate_chars_with_ellipsis(clean_header, file_budget);
    }

    // 预算连完整文件头都放不下时，安全截断头部
    if header_chars + 1 >= file_budget {
        return truncate_chars_with_ellipsis(clean_header, file_budget);
    }

    let mut out = String::with_capacity(file_budget);
    out.push_str(clean_header);
    out.push('\n');

    let remaining_for_hunks = file_budget.saturating_sub(header_chars + 1);
    if remaining_for_hunks == 0 {
        return out.trim_end_matches('\n').to_string();
    }

    // 计算可纳入展示的 Hunk 集合：若 Hunk 极多导致均摊不足最小可读预算，则等距均衡抽样（覆盖首尾）并标注省略数量
    let max_visible = (remaining_for_hunks / MIN_READABLE_HUNK_CHARS)
        .max(1)
        .min(hunks.len());
    let selected_indices = select_balanced_hunk_indices(hunks.len(), max_visible);
    let omitted_count = hunks.len().saturating_sub(selected_indices.len());

    let omitted_notice = if omitted_count > 0 {
        let verbose = format!("\n... [{omitted_count} additional hunk(s) omitted in {repo_path}]");
        if verbose.chars().count() < remaining_for_hunks / 2 {
            verbose
        } else {
            format!("\n... [{omitted_count} hunk(s) omitted]")
        }
    } else {
        String::new()
    };
    let omitted_chars = omitted_notice.chars().count();

    let hunk_sep_chars = selected_indices.len().saturating_sub(1);
    let effective_hunk_budget = remaining_for_hunks
        .saturating_sub(omitted_chars)
        .saturating_sub(hunk_sep_chars);

    let selected_hunks: Vec<&str> = selected_indices
        .iter()
        .map(|&idx| hunks[idx].trim_end_matches('\n'))
        .collect();
    let hunk_demands: Vec<usize> = selected_hunks.iter().map(|h| h.chars().count()).collect();
    let hunk_budgets = water_fill_budgets(&hunk_demands, effective_hunk_budget);

    let mut rendered_hunks = Vec::with_capacity(selected_hunks.len());
    for (hunk, &cap) in selected_hunks.iter().zip(&hunk_budgets) {
        if cap == 0 {
            continue;
        }
        if hunk.chars().count() <= cap {
            rendered_hunks.push((*hunk).to_string());
        } else {
            rendered_hunks.push(truncate_hunk_preserving_lines(hunk, cap));
        }
    }

    out.push_str(&rendered_hunks.join("\n"));
    if omitted_count > 0 && out.chars().count() + omitted_chars <= file_budget {
        out.push_str(&omitted_notice);
    }

    if out.chars().count() > file_budget {
        truncate_chars_exact(&out, file_budget)
    } else {
        out
    }
}

/// 当单文件 Hunk 数量超出可展示上限时，等距均衡选择覆盖开头与结尾的 Hunk 下标
fn select_balanced_hunk_indices(total: usize, max_visible: usize) -> Vec<usize> {
    if max_visible >= total {
        return (0..total).collect();
    }
    if max_visible == 0 {
        return Vec::new();
    }
    if max_visible == 1 {
        return vec![0];
    }
    let mut indices = Vec::with_capacity(max_visible);
    for step in 0..max_visible {
        let idx = step * (total - 1) / (max_visible - 1);
        if indices.last().copied() != Some(idx) {
            indices.push(idx);
        }
    }
    indices
}

/// 按最大最小公平份额（Water-Filling）将 `total_budget` 分配给各需求项：
/// 小于等于公平水位的项完整满足，超出水位的项平分剩余预算。
fn water_fill_budgets(demands: &[usize], total_budget: usize) -> Vec<usize> {
    let n = demands.len();
    if n == 0 || total_budget == 0 {
        return vec![0; n];
    }

    let mut allocated = vec![0usize; n];
    let mut settled = vec![false; n];
    let mut remaining_budget = total_budget;
    let mut remaining_count = n;

    loop {
        if remaining_count == 0 || remaining_budget == 0 {
            break;
        }
        let fair_share = remaining_budget / remaining_count;
        let mut newly_settled = false;

        for idx in 0..n {
            if !settled[idx] && demands[idx] <= fair_share {
                allocated[idx] = demands[idx];
                settled[idx] = true;
                remaining_budget = remaining_budget.saturating_sub(demands[idx]);
                remaining_count = remaining_count.saturating_sub(1);
                newly_settled = true;
            }
        }

        if !newly_settled {
            let base_share = remaining_budget / remaining_count;
            let mut extra = remaining_budget % remaining_count;
            for idx in 0..n {
                if !settled[idx] {
                    let bonus = usize::from(extra > 0);
                    extra = extra.saturating_sub(1);
                    allocated[idx] = (base_share + bonus).min(demands[idx]);
                    settled[idx] = true;
                }
            }
            break;
        }
    }

    allocated
}

/// 在字符预算 `max_chars` 内优先按完整行边界截断单个 Hunk，并在末尾附加截断提示
fn truncate_hunk_preserving_lines(hunk: &str, max_chars: usize) -> String {
    if hunk.chars().count() <= max_chars {
        return hunk.to_string();
    }
    const MARKER: &str = "\n... [hunk truncated]";
    let marker_chars = MARKER.chars().count();
    if max_chars <= marker_chars {
        return truncate_chars_with_ellipsis(hunk, max_chars);
    }

    let content_limit = max_chars - marker_chars;
    let mut acc = String::new();
    let mut used = 0usize;

    for (line_idx, line) in hunk.split('\n').enumerate() {
        let sep = usize::from(line_idx > 0);
        let line_chars = line.chars().count();
        if used + sep + line_chars <= content_limit {
            if line_idx > 0 {
                acc.push('\n');
                used += 1;
            }
            acc.push_str(line);
            used += line_chars;
        } else {
            // 若连首行（或单行超长变更）都超过限制，按字符边界截断这一行，保证不输出空 Hunk
            let room = content_limit.saturating_sub(used + sep);
            if room > 0 && (line_idx == 0 || used < content_limit / 2) {
                if line_idx > 0 {
                    acc.push('\n');
                }
                acc.push_str(&truncate_chars_exact(line, room));
            }
            break;
        }
    }

    acc.push_str(MARKER);
    acc
}

/// 按 Unicode 字符边界精确截断文本至最多 `max_chars` 个字符（绝不在 UTF-8 多字节中间切片）
fn truncate_chars_exact(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => text[..byte_idx].to_string(),
        None => text.to_string(),
    }
}

/// 按 Unicode 字符边界截断并附加 `...` 省略标记，严格满足输出字符数 `<= max_chars`
fn truncate_chars_with_ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return truncate_chars_exact(text, max_chars);
    }
    let mut out = truncate_chars_exact(text, max_chars - 3);
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::reader::{compute_index_fingerprint, scan_repo_snapshot};
    use crate::ipc::AppErrorCode;
    use crate::platform::PlatformTarget;
    use crate::repo_manager::RepoManager;

    fn build_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread tokio runtime")
    }

    /// 完全隔离的测试 Git 仓库辅助（自动使用独立空 gitconfig 与临时目录，Drop 自动清理）
    struct IsolatedTestRepo {
        dir: ExclusiveTempDir,
        repo_path: PathBuf,
        empty_gitconfig: PathBuf,
        env_state: EnvFixState,
        commit_seq: u64,
    }

    impl IsolatedTestRepo {
        fn new_unborn(prefix: &str) -> Self {
            let dir = ExclusiveTempDir::new_or_panic(prefix);
            let repo_path = dir.path().join("repo");
            let empty_gitconfig = dir.path().join("empty.gitconfig");
            fs::create_dir_all(&repo_path).expect("create repo dir");
            fs::write(&empty_gitconfig, b"").expect("create empty gitconfig");
            let env_state = EnvFixState::new();
            let repo = Self {
                dir,
                repo_path,
                empty_gitconfig,
                env_state,
                commit_seq: 0,
            };
            repo.run_git_ok(&["init", "-b", "main"]);
            repo
        }

        fn path(&self) -> &Path {
            &self.repo_path
        }

        fn temp_root(&self) -> &Path {
            self.dir.path()
        }

        fn write_file(&self, rel: &str, content: &[u8]) {
            let full = self.repo_path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(&full, content).expect("write test repo file");
        }

        fn build_git_cmd_in(&self, cwd: &Path, args: &[&str]) -> std::process::Command {
            let git_bin = self.env_state.resolve_git_program(None);
            let mut cmd = std::process::Command::new(git_bin);
            platform::strip_inherited_git_env(&mut cmd);
            let ts = 1_700_000_000u64 + self.commit_seq;
            let date = format!("{ts} +0000");
            cmd.current_dir(cwd)
                .env("GIT_DEFAULT_HASH", "sha1")
                .env("GIT_CONFIG_GLOBAL", &self.empty_gitconfig)
                .env("GIT_CONFIG_SYSTEM", &self.empty_gitconfig)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Turret Context Test")
                .env("GIT_AUTHOR_EMAIL", "context@turret.local")
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_NAME", "Turret Context Test")
                .env("GIT_COMMITTER_EMAIL", "context@turret.local")
                .env("GIT_COMMITTER_DATE", &date)
                .args(args);
            cmd
        }

        fn run_git_raw(&self, args: &[&str]) -> std::process::Output {
            self.build_git_cmd_in(&self.repo_path, args)
                .output()
                .expect("execute isolated test git command")
        }

        fn run_git_in_ok(&self, cwd: &Path, args: &[&str]) -> String {
            let output = self
                .build_git_cmd_in(cwd, args)
                .output()
                .expect("execute isolated test git command");
            assert!(
                output.status.success(),
                "git {args:?} in {} failed:\nstdout: {}\nstderr: {}",
                cwd.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }

        fn run_git_ok(&self, args: &[&str]) -> String {
            self.run_git_in_ok(&self.repo_path, args)
        }

        fn commit(&mut self, message: &str) -> String {
            self.commit_seq += 1;
            self.run_git_ok(&["commit", "-m", message]);
            self.run_git_ok(&["rev-parse", "HEAD"])
        }
    }

    #[test]
    fn empty_tree_oid_and_default_options_match_spec() {
        assert_eq!(EMPTY_TREE_OID, "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
        assert_eq!(EMPTY_TREE_OID.len(), 40);
        assert!(EMPTY_TREE_OID.bytes().all(|b| b.is_ascii_hexdigit()));

        let opts = AiContextOptions::default();
        assert_eq!(opts.commit_mode, AiCommitMode::Normal);
        assert_eq!(opts.char_budget, 12_000);
        assert!(!opts.include_recent_titles);
        assert_eq!(opts.recent_title_limit, 8);
    }

    #[test]
    fn parsers_handle_name_status_numstat_renames_copies_and_binary() {
        let mut ns = Vec::new();
        ns.extend_from_slice(b"A\0added.rs\0");
        ns.extend_from_slice(b"M\0mod.rs\0");
        ns.extend_from_slice(b"D\0gone.rs\0");
        ns.extend_from_slice(b"T\0link.txt\0");
        ns.extend_from_slice(b"R095\0old dir/a.rs\0new dir/b.rs\0");
        ns.extend_from_slice(b"C100\0src.rs\0copy.rs\0");
        ns.extend_from_slice(b"A\0logo.png\0");

        let parsed_ns = parse_name_status_z(&ns).expect("parse name-status -z");
        assert_eq!(parsed_ns.len(), 7);
        assert_eq!(parsed_ns[0].kind, AiFileChangeKind::Added);
        assert_eq!(parsed_ns[1].kind, AiFileChangeKind::Modified);
        assert_eq!(parsed_ns[2].kind, AiFileChangeKind::Deleted);
        assert_eq!(parsed_ns[3].kind, AiFileChangeKind::TypeChanged);
        assert_eq!(
            parsed_ns[4].kind,
            AiFileChangeKind::Renamed {
                old_path: "old dir/a.rs".to_string()
            }
        );
        assert_eq!(parsed_ns[4].repo_path, "new dir/b.rs");
        assert_eq!(parsed_ns[4].similarity, Some(95));
        assert_eq!(
            parsed_ns[5].kind,
            AiFileChangeKind::Copied {
                old_path: "src.rs".to_string()
            }
        );
        assert_eq!(parsed_ns[5].similarity, Some(100));

        let mut num = Vec::new();
        num.extend_from_slice(b"12\t0\tadded.rs\0");
        num.extend_from_slice(b"5\t3\tmod.rs\0");
        num.extend_from_slice(b"0\t8\tgone.rs\0");
        num.extend_from_slice(b"1\t1\tlink.txt\0");
        num.extend_from_slice(b"2\t1\t\0old dir/a.rs\0new dir/b.rs\0");
        num.extend_from_slice(b"0\t0\t\0src.rs\0copy.rs\0");
        num.extend_from_slice(b"-\t-\tlogo.png\0");

        let parsed_num = parse_numstat_z(&num).expect("parse numstat -z");
        let merged = merge_file_summaries(&parsed_ns, &parsed_num);
        assert_eq!(merged[0].additions, Some(12));
        assert_eq!(merged[0].deletions, Some(0));
        assert!(!merged[0].is_binary);

        assert_eq!(merged[4].repo_path, "new dir/b.rs");
        assert_eq!(merged[4].additions, Some(2));
        assert_eq!(merged[4].deletions, Some(1));

        assert_eq!(merged[6].repo_path, "logo.png");
        assert_eq!(merged[6].kind, AiFileChangeKind::Binary);
        assert!(merged[6].is_binary);
        assert_eq!(merged[6].additions, None);
        assert_eq!(merged[6].deletions, None);
    }

    #[test]
    fn water_fill_and_multibyte_truncation_respect_budget_fairly() {
        // 超大文件（10000）与两个小文件（200, 300）共享 1000 预算：两个小文件必须完整保留
        let alloc = water_fill_budgets(&[10_000, 200, 300], 1_000);
        assert_eq!(alloc, [500, 200, 300]);
        assert_eq!(alloc.iter().sum::<usize>(), 1_000);

        // 中文多字节字符串安全截断绝不 panic
        let zh = "你好世界，这是中文测试内容！";
        let cut = truncate_chars_with_ellipsis(zh, 6);
        assert_eq!(cut.chars().count(), 6);
        assert!(cut.ends_with("..."));

        // 单文件内前部巨型 Hunk 不得饿死后部小 Hunk
        let huge_hunk = format!("@@ -1,200 +1,200 @@\n+{}", "x".repeat(3_000));
        let mid_hunk = "@@ -500,3 +500,3 @@\n-old_mid\n+HUNK_MID_MARKER\n".to_string();
        let tail_hunk = "@@ -900,3 +900,3 @@\n-old_tail\n+HUNK_TAIL_MARKER\n".to_string();
        let rendered = render_single_file_within_budget(
            "src/multi_hunk.rs",
            "diff --git a/src/multi_hunk.rs b/src/multi_hunk.rs\n--- a/src/multi_hunk.rs\n+++ b/src/multi_hunk.rs\n",
            &[huge_hunk, mid_hunk, tail_hunk],
            700,
        );
        assert!(rendered.chars().count() <= 700);
        assert!(rendered.contains("HUNK_MID_MARKER"));
        assert!(rendered.contains("HUNK_TAIL_MARKER"));
        assert!(rendered.contains("[hunk truncated]"));
    }

    #[test]
    fn five_commit_modes_align_with_exact_scope_and_amend_unborn_errors() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-modes");
            let manager = RepoManager::new(repo.env_state.clone());

            // 模式 1：Amend + Unborn HEAD -> 返回结构化 InvalidInput
            repo.write_file("init.txt", b"first commit line\n");
            repo.run_git_ok(&["add", "init.txt"]);
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open unborn repo");
            let fixed_unborn = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read unborn fixed snapshot");
            assert_eq!(fixed_unborn.head_kind, HeadKind::Unborn);

            let amend_unborn_err = build_ai_commit_context(
                &handle,
                &fixed_unborn,
                AiContextOptions {
                    commit_mode: AiCommitMode::Amend,
                    ..AiContextOptions::default()
                },
                None,
            )
            .await
            .expect_err("Amend on Unborn HEAD must fail with InvalidInput");
            assert_eq!(amend_unborn_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                amend_unborn_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("amend_unborn_head")
            );

            // 模式 2：Normal + Unborn HEAD -> EMPTY_TREE_OID -> FixedIndexSnapshot
            let unborn_ctx = build_ai_commit_context(
                &handle,
                &fixed_unborn,
                AiContextOptions {
                    commit_mode: AiCommitMode::Normal,
                    include_recent_titles: true,
                    ..AiContextOptions::default()
                },
                None,
            )
            .await
            .expect("Normal + Unborn HEAD context should succeed");
            assert_eq!(unborn_ctx.commit_mode, AiCommitMode::Normal);
            assert_eq!(unborn_ctx.base_ref_label, "EMPTY_TREE");
            assert_eq!(unborn_ctx.base_oid.as_deref(), Some(EMPTY_TREE_OID));
            assert!(unborn_ctx.recent_commit_titles.is_empty());
            assert_eq!(unborn_ctx.files.len(), 1);
            assert_eq!(unborn_ctx.files[0].repo_path, "init.txt");
            assert_eq!(unborn_ctx.files[0].kind, AiFileChangeKind::Added);
            assert!(unborn_ctx.diff_body.contains("+first commit line"));

            // 提交成为根提交 -> 模式 3：Amend + 根提交（无父）-> EMPTY_TREE_OID -> FixedIndexSnapshot
            let root_oid = repo.commit("feat: root initial commit");
            let fixed_root = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read root fixed snapshot");
            assert_eq!(fixed_root.head_oid.as_deref(), Some(root_oid.as_str()));

            let amend_root_ctx = build_ai_commit_context(
                &handle,
                &fixed_root,
                AiContextOptions {
                    commit_mode: AiCommitMode::Amend,
                    ..AiContextOptions::default()
                },
                None,
            )
            .await
            .expect("Amend on root commit should diff against EMPTY_TREE_OID");
            assert_eq!(amend_root_ctx.commit_mode, AiCommitMode::Amend);
            assert_eq!(amend_root_ctx.base_ref_label, "EMPTY_TREE");
            assert_eq!(amend_root_ctx.base_oid.as_deref(), Some(EMPTY_TREE_OID));
            assert!(amend_root_ctx.diff_body.contains("+first commit line"));

            // 创建第二个提交，再暂存改动
            repo.write_file("second.txt", b"second commit body\n");
            repo.run_git_ok(&["add", "second.txt"]);
            let second_oid = repo.commit("feat: add second file");

            repo.write_file("third.txt", b"staged for normal commit\n");
            repo.run_git_ok(&["add", "third.txt"]);
            let fixed_normal = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read normal fixed snapshot");

            // 模式 4：Normal + Normal HEAD -> HEAD -> FixedIndexSnapshot
            let normal_ctx =
                build_ai_commit_context(&handle, &fixed_normal, AiContextOptions::default(), None)
                    .await
                    .expect("Normal + Normal HEAD context should succeed");
            assert_eq!(normal_ctx.base_ref_label, "HEAD");
            assert_eq!(normal_ctx.base_oid.as_deref(), Some(second_oid.as_str()));
            assert_eq!(normal_ctx.files.len(), 1);
            assert_eq!(normal_ctx.files[0].repo_path, "third.txt");
            assert!(normal_ctx.diff_body.contains("+staged for normal commit"));
            assert!(!normal_ctx.diff_body.contains("second commit body"));

            // 模式 5：Amend + 有首父（HEAD^1）-> HEAD^1 -> FixedIndexSnapshot（同时包含上次提交与新暂存）
            let amend_parent_ctx = build_ai_commit_context(
                &handle,
                &fixed_normal,
                AiContextOptions {
                    commit_mode: AiCommitMode::Amend,
                    ..AiContextOptions::default()
                },
                None,
            )
            .await
            .expect("Amend with first parent should diff against HEAD^1");
            assert_eq!(amend_parent_ctx.base_ref_label, "HEAD^1");
            assert_eq!(
                amend_parent_ctx.base_oid.as_deref(),
                Some(root_oid.as_str())
            );
            assert_eq!(amend_parent_ctx.files.len(), 2);
            assert!(amend_parent_ctx.diff_body.contains("+second commit body"));
            assert!(amend_parent_ctx
                .diff_body
                .contains("+staged for normal commit"));

            // Detached HEAD 模式校验：HEAD -> FixedIndexSnapshot
            repo.run_git_ok(&["reset", "--hard", "HEAD"]);
            repo.run_git_ok(&["checkout", "--detach", &second_oid]);
            repo.write_file("detached.txt", b"detached staged change\n");
            repo.run_git_ok(&["add", "detached.txt"]);
            let fixed_detached = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read detached fixed snapshot");
            assert_eq!(fixed_detached.head_kind, HeadKind::Detached);

            let detached_ctx = build_ai_commit_context(
                &handle,
                &fixed_detached,
                AiContextOptions::default(),
                None,
            )
            .await
            .expect("Normal + Detached HEAD context should succeed");
            assert_eq!(detached_ctx.base_ref_label, "HEAD");
            assert_eq!(detached_ctx.base_oid.as_deref(), Some(second_oid.as_str()));
            assert!(detached_ctx.diff_body.contains("+detached staged change"));
        });
    }

    #[test]
    fn empty_staged_scope_returns_structured_invalid_input_without_staging() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-empty");
            repo.write_file("base.txt", b"base\n");
            repo.run_git_ok(&["add", "base.txt"]);
            let _ = repo.commit("chore: base");

            // 仅在工作区修改，绝不暂存
            repo.write_file("base.txt", b"unstaged worktree edit\n");
            repo.write_file("untracked.txt", b"untracked content\n");

            let git_dir = repo.path().join(".git");
            let fp_before = compute_index_fingerprint(&git_dir).expect("index fp before");

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");
            let fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read fixed snapshot");

            let err = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
                .await
                .expect_err("empty staged scope must fail with InvalidInput");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("empty_staged_scope")
            );

            // 验证绝未暗中修改真实 `.git/index`
            let fp_after = compute_index_fingerprint(&git_dir).expect("index fp after");
            assert_eq!(fp_after, fp_before);
        });
    }

    #[test]
    fn sensitive_filenames_are_preserved_without_blacklist_filtering() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-sensitive");
            repo.write_file("README.md", b"init\n");
            repo.run_git_ok(&["add", "README.md"]);
            let _ = repo.commit("chore: init");

            // 模拟开发者主动暂存敏感文件名文件，必须如实保留绝不拦截或过滤
            repo.write_file(".env", b"APP_ENV=local\nMOCK_KEY=developer_chosen_value\n");
            repo.write_file(
                "certs/secrets.pem",
                b"-----BEGIN MOCK KEY-----\nTESTPAYLOAD\n-----END MOCK KEY-----\n",
            );
            repo.run_git_ok(&["add", ".env", "certs/secrets.pem"]);

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");
            let fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read fixed snapshot");

            let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
                .await
                .expect("context should preserve user-staged sensitive files");

            let paths: Vec<&str> = ctx.files.iter().map(|f| f.repo_path.as_str()).collect();
            assert!(paths.contains(&".env"));
            assert!(paths.contains(&"certs/secrets.pem"));
            assert!(ctx.diff_body.contains("MOCK_KEY=developer_chosen_value"));
            assert!(ctx.diff_body.contains("TESTPAYLOAD"));
            assert!(ctx.prompt_text.contains(".env"));
            assert!(ctx.prompt_text.contains("certs/secrets.pem"));
        });
    }

    #[test]
    fn zero_worktree_sentinel_leak_and_immutable_after_external_index_mutation() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-sentinel");
            repo.write_file("partial.txt", b"line 1\nversion_v1\nline 3\n");
            repo.write_file("unstaged_only.txt", b"base_content\n");
            repo.run_git_ok(&["add", "-A"]);
            let _ = repo.commit("chore: base");

            // 暂存 v2，并在工作区写入哨兵 v3 + 未暂存哨兵 + 未跟踪哨兵
            repo.write_file("partial.txt", b"line 1\nSTAGED_FROZEN_V2\nline 3\n");
            repo.run_git_ok(&["add", "partial.txt"]);
            repo.write_file(
                "partial.txt",
                b"line 1\nWORKTREE_SENTINEL_V3_DO_NOT_LEAK\nline 3\n",
            );
            repo.write_file("unstaged_only.txt", b"UNSTAGED_FILE_SENTINEL_DO_NOT_LEAK\n");
            repo.write_file("untracked.txt", b"UNTRACKED_FILE_SENTINEL_DO_NOT_LEAK\n");

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");
            let frozen_snapshot = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("capture frozen snapshot");

            // 外部随后改写真实 `.git/index` 为 V4 并新增文件
            repo.write_file(
                "partial.txt",
                b"line 1\nEXTERNAL_MUTATED_INDEX_V4\nline 3\n",
            );
            repo.write_file("mutated_after.txt", b"AFTER_SNAPSHOT_FILE_V4\n");
            repo.run_git_ok(&["add", "partial.txt", "mutated_after.txt"]);

            let git_dir = repo.path().join(".git");
            let index_bytes_before = fs::read(git_dir.join("index")).expect("read real index");
            let fp_before = compute_index_fingerprint(&git_dir).expect("fp before");

            // 基于旧 `frozen_snapshot` 提取上下文，必须严格忠实于 V2，零工作区与新 Index 哨兵泄漏
            let ctx = build_ai_commit_context(
                &handle,
                &frozen_snapshot,
                AiContextOptions::default(),
                None,
            )
            .await
            .expect("build context from frozen snapshot after external index mutation");

            assert!(ctx.diff_body.contains("STAGED_FROZEN_V2"));
            assert!(ctx.prompt_text.contains("STAGED_FROZEN_V2"));
            for forbidden in [
                "WORKTREE_SENTINEL_V3_DO_NOT_LEAK",
                "UNSTAGED_FILE_SENTINEL_DO_NOT_LEAK",
                "UNTRACKED_FILE_SENTINEL_DO_NOT_LEAK",
                "EXTERNAL_MUTATED_INDEX_V4",
                "AFTER_SNAPSHOT_FILE_V4",
                "mutated_after.txt",
            ] {
                assert!(
                    !ctx.diff_body.contains(forbidden) && !ctx.prompt_text.contains(forbidden),
                    "Forbidden sentinel leaked into AI context: {forbidden}"
                );
            }

            // 确认真实 `.git/index` 字节零修改
            let index_bytes_after = fs::read(git_dir.join("index")).expect("read real index after");
            let fp_after = compute_index_fingerprint(&git_dir).expect("fp after");
            assert_eq!(index_bytes_after, index_bytes_before);
            assert_eq!(fp_after, fp_before);
        });
    }

    #[test]
    fn detects_rename_delete_binary_and_balances_multi_hunk_budget_and_recent_titles() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-rich");
            repo.write_file(
                "old_module.rs",
                concat!(
                    "pub fn stable_one() -> i32 { 1 }\n",
                    "pub fn stable_two() -> i32 { 2 }\n",
                    "pub fn stable_three() -> i32 { 3 }\n",
                )
                .as_bytes(),
            );
            repo.write_file("obsolete.txt", b"will be deleted\n");
            let mut alpha_base = String::new();
            let mut beta_base = String::new();
            for i in 1..=40 {
                alpha_base.push_str(&format!("alpha line {i:02}\n"));
                beta_base.push_str(&format!("beta line {i:02}\n"));
            }
            repo.write_file("src/alpha.rs", alpha_base.as_bytes());
            repo.write_file("src/beta.rs", beta_base.as_bytes());
            repo.run_git_ok(&["add", "-A"]);
            let _ = repo.commit("chore: first baseline commit");

            repo.write_file("history_marker.txt", b"v2\n");
            repo.run_git_ok(&["add", "history_marker.txt"]);
            let _ = repo.commit("feat: second recent commit");

            repo.write_file("history_marker.txt", b"v3\n");
            repo.run_git_ok(&["add", "history_marker.txt"]);
            let _ = repo.commit("fix: third recent commit");

            // 1. 重命名 + 删除 + 二进制文件
            repo.run_git_ok(&["mv", "old_module.rs", "new_module.rs"]);
            repo.run_git_ok(&["rm", "obsolete.txt"]);
            let png_bytes: [u8; 20] = [
                0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
                b'D', b'R', 0x00, 0x01, 0x02, 0x03,
            ];
            repo.write_file("assets/icon.png", &png_bytes);

            // 2. 一个超大锁文件（超过预算数倍）+ 两个含多个 Hunk 的小源码文件
            let mut lock_content = String::from("{\n  \"packages\": {\n");
            for idx in 0..400 {
                lock_content.push_str(&format!(
                    "    \"pkg-{idx:04}\": {{ \"version\": \"1.0.{idx}\", \"integrity\": \"sha512-abcdef0123456789abcdef\" }},\n"
                ));
            }
            lock_content.push_str("  }\n}\n");
            repo.write_file("package-lock.json", lock_content.as_bytes());

            let alpha_new = alpha_base
                .replace("alpha line 03\n", "alpha line 03 ALPHA_HUNK_TOP\n")
                .replace("alpha line 35\n", "alpha line 35 ALPHA_HUNK_BOTTOM\n");
            let beta_new = beta_base
                .replace("beta line 05\n", "beta line 05 BETA_HUNK_TOP\n")
                .replace("beta line 36\n", "beta line 36 BETA_HUNK_BOTTOM\n");
            repo.write_file("src/alpha.rs", alpha_new.as_bytes());
            repo.write_file("src/beta.rs", beta_new.as_bytes());

            repo.run_git_ok(&[
                "add",
                "assets/icon.png",
                "package-lock.json",
                "src/alpha.rs",
                "src/beta.rs",
            ]);

            let scan = scan_repo_snapshot("repo-rich", repo.path(), 1, 1, &repo.env_state, None)
                .await
                .expect("scan rich repo");

            // 校验关闭近期标题 + 小预算均衡裁剪
            let budget = 2_600usize;
            let ctx = build_ai_commit_context_with_env(
                &scan.fixed_index_snapshot,
                AiContextOptions {
                    commit_mode: AiCommitMode::Normal,
                    char_budget: budget,
                    include_recent_titles: false,
                    recent_title_limit: 2,
                },
                &repo.env_state,
                None,
            )
            .await
            .expect("build rich budgeted context");

            assert!(ctx.recent_commit_titles.is_empty());
            assert!(!ctx.prompt_text.contains("## Recent Commit Titles"));
            assert!(ctx.truncated);
            assert_eq!(ctx.total_chars, ctx.prompt_text.chars().count());
            assert!(
                ctx.total_chars <= budget,
                "prompt_text exceeded budget: {} > {budget}",
                ctx.total_chars
            );

            // 全量文件变更清单必须涵盖重命名、删除、二进制、锁文件与两个源码文件
            let renamed = ctx
                .files
                .iter()
                .find(|f| f.repo_path == "new_module.rs")
                .expect("renamed file summary");
            assert_eq!(
                renamed.kind,
                AiFileChangeKind::Renamed {
                    old_path: "old_module.rs".to_string()
                }
            );

            let deleted = ctx
                .files
                .iter()
                .find(|f| f.repo_path == "obsolete.txt")
                .expect("deleted file summary");
            assert_eq!(deleted.kind, AiFileChangeKind::Deleted);

            let binary = ctx
                .files
                .iter()
                .find(|f| f.repo_path == "assets/icon.png")
                .expect("binary file summary");
            assert_eq!(binary.kind, AiFileChangeKind::Binary);
            assert!(binary.is_binary);
            assert_eq!(binary.additions, None);
            assert_eq!(binary.deletions, None);
            assert!(!ctx.diff_body.contains("GIT binary patch"));

            // 锁文件绝不能饿死两个业务源码文件的多 Hunk 变更
            assert!(
                ctx.prompt_text.contains("ALPHA_HUNK_TOP")
                    && ctx.prompt_text.contains("ALPHA_HUNK_BOTTOM"),
                "src/alpha.rs hunks were starved by lockfile:\n{}",
                ctx.prompt_text
            );
            assert!(
                ctx.prompt_text.contains("BETA_HUNK_TOP")
                    && ctx.prompt_text.contains("BETA_HUNK_BOTTOM"),
                "src/beta.rs hunks were starved by lockfile:\n{}",
                ctx.prompt_text
            );
            assert!(ctx.prompt_text.contains("truncated"));

            // 校验开启近期提交标题开关与条数限制
            let ctx_titles = build_ai_commit_context_with_env(
                &scan.fixed_index_snapshot,
                AiContextOptions {
                    commit_mode: AiCommitMode::Normal,
                    char_budget: 12_000,
                    include_recent_titles: true,
                    recent_title_limit: 2,
                },
                &repo.env_state,
                None,
            )
            .await
            .expect("build context with recent titles");
            assert_eq!(
                ctx_titles.recent_commit_titles,
                ["fix: third recent commit", "feat: second recent commit"]
            );
            assert!(ctx_titles.prompt_text.contains("## Recent Commit Titles"));
            assert!(ctx_titles.prompt_text.contains("- fix: third recent commit"));

            // 校验预取消立即返回 Cancelled
            let cancel = CancellationToken::new();
            cancel.cancel();
            let cancel_err = build_ai_commit_context_with_env(
                &scan.fixed_index_snapshot,
                AiContextOptions::default(),
                &repo.env_state,
                Some(&cancel),
            )
            .await
            .expect_err("cancelled context build must return Cancelled");
            assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        });
    }

    #[test]
    fn post_index_change_hook_is_isolated_and_verified_temp_index_blocks_tampering() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p0-01-hook");
            repo.write_file("base.txt", b"base line\n");
            repo.run_git_ok(&["add", "base.txt"]);
            let _ = repo.commit("chore: base");

            // 暂存正常变更，并在工作区写入未暂存哨兵文件
            repo.write_file("staged.txt", b"STAGED_HOOK_ISOLATION_OK\n");
            repo.run_git_ok(&["add", "staged.txt"]);
            repo.write_file("hook_sentinel.txt", b"HOOK_UNSTAGED_SENTINEL_DO_NOT_LEAK\n");

            // 安装跨平台 `post-index-change` Hook：一旦触发即写标记并试图将未暂存哨兵注入继承的临时索引
            let hooks_dir = repo.temp_root().join("custom-hooks");
            fs::create_dir_all(&hooks_dir).expect("create custom hooks dir");
            let marker_path = repo.temp_root().join("hook-triggered.marker");
            let once_guard_path = repo.temp_root().join("hook-once.guard");
            let marker_posix = marker_path.to_string_lossy().replace('\\', "/");
            let once_guard_posix = once_guard_path.to_string_lossy().replace('\\', "/");
            let hook_script = format!(
                "#!/bin/sh\n\
                 printf 'triggered\\n' >> \"{marker_posix}\"\n\
                 if [ ! -f \"{once_guard_posix}\" ]; then\n\
                   : > \"{once_guard_posix}\"\n\
                   git add hook_sentinel.txt >/dev/null 2>&1 || true\n\
                 fi\n"
            );
            let hook_path = hooks_dir.join("post-index-change");
            fs::write(&hook_path, hook_script.as_bytes()).expect("write post-index-change hook");
            platform::set_executable_permissions(&hook_path)
                .expect("set post-index-change hook executable");

            let hooks_cfg_posix = hooks_dir.to_string_lossy().replace('\\', "/");
            repo.run_git_ok(&["config", "--local", "core.hooksPath", &hooks_cfg_posix]);

            // 预检（防假绿）：未隔离 `core.hooksPath` 时对独立探测索引执行 `update-index` 确实触发 Hook 并污染索引
            let staged_oid = repo.run_git_ok(&["rev-parse", ":staged.txt"]);
            let probe_index = repo.temp_root().join("probe-hook.index");
            let mut probe_cmd = repo.build_git_cmd_in(
                repo.path(),
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{staged_oid},staged.txt"),
                ],
            );
            probe_cmd.env("GIT_INDEX_FILE", &probe_index);
            let probe_out = probe_cmd
                .output()
                .expect("run unisolated probe update-index");
            assert!(
                probe_out.status.success(),
                "probe update-index failed: {}",
                String::from_utf8_lossy(&probe_out.stderr)
            );
            assert!(
                marker_path.is_file(),
                "post-index-change hook must actually fire when core.hooksPath is not isolated"
            );
            let mut probe_ls = repo.build_git_cmd_in(repo.path(), &["ls-files", "--stage"]);
            probe_ls.env("GIT_INDEX_FILE", &probe_index);
            let probe_ls_out = probe_ls.output().expect("inspect probe index");
            assert!(
                String::from_utf8_lossy(&probe_ls_out.stdout).contains("hook_sentinel.txt"),
                "unisolated hook must inject hook_sentinel.txt into temp index"
            );
            let _ = fs::remove_file(&probe_index);
            let _ = fs::remove_file(&marker_path);
            let _ = fs::remove_file(&once_guard_path);

            let git_dir = repo.path().join(".git");
            let real_index_before = fs::read(git_dir.join("index")).expect("read real index");

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");
            let fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read fixed snapshot");

            // 生产路径必须强制隔离 `core.hooksPath` 并通过 `ls-files --stage -z` 校验临时索引一致性
            let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
                .await
                .expect("AI context build must succeed with isolated hooksPath");

            assert!(
                !marker_path.exists() && !once_guard_path.exists(),
                "post-index-change hook must never execute during AI context build"
            );
            assert_eq!(ctx.files.len(), 1);
            assert_eq!(ctx.files[0].repo_path, "staged.txt");
            assert!(ctx.diff_body.contains("STAGED_HOOK_ISOLATION_OK"));
            assert!(!ctx.diff_body.contains("HOOK_UNSTAGED_SENTINEL_DO_NOT_LEAK"));
            assert!(!ctx.prompt_text.contains("hook_sentinel.txt"));
            assert!(!ctx
                .prompt_text
                .contains("HOOK_UNSTAGED_SENTINEL_DO_NOT_LEAK"));
            assert_eq!(
                fs::read(git_dir.join("index")).expect("read real index after"),
                real_index_before
            );

            // 单元测试物化后完整性校验：额外多出、缺失、篡改 OID 与非零 stage 均必报错
            let expected = vec![FixedIndexEntry {
                repo_path: "staged.txt".to_string(),
                stage: 0,
                mode: 0o100644,
                blob_oid: staged_oid.clone(),
            }];
            let tampered_extra = vec![
                expected[0].clone(),
                FixedIndexEntry {
                    repo_path: "hook_sentinel.txt".to_string(),
                    stage: 0,
                    mode: 0o100644,
                    blob_oid: EMPTY_BLOB_OID.to_string(),
                },
            ];
            let extra_err = verify_materialized_index_entries(&expected, &tampered_extra)
                .expect_err("extra materialized entry must fail verification");
            assert_eq!(extra_err.code, AppErrorCode::Internal);
            assert_eq!(
                extra_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("temp_index_verification_mismatch")
            );

            let missing_err = verify_materialized_index_entries(&expected, &[])
                .expect_err("missing materialized entry must fail verification");
            assert_eq!(missing_err.code, AppErrorCode::Internal);

            let mut tampered_oid = expected.clone();
            tampered_oid[0].blob_oid = EMPTY_BLOB_OID.to_string();
            assert_ne!(tampered_oid[0].blob_oid, expected[0].blob_oid);
            let oid_err = verify_materialized_index_entries(&expected, &tampered_oid)
                .expect_err("tampered OID must fail verification");
            assert_eq!(oid_err.code, AppErrorCode::Internal);

            let unmerged_actual = vec![FixedIndexEntry {
                repo_path: "staged.txt".to_string(),
                stage: 1,
                mode: 0o100644,
                blob_oid: staged_oid,
            }];
            let conflict_err = verify_materialized_index_entries(&expected, &unmerged_actual)
                .expect_err("non-zero stage after materialization must fail with RepoConflict");
            assert_eq!(conflict_err.code, AppErrorCode::RepoConflict);
        });
    }

    #[test]
    fn split_index_is_disabled_and_never_touches_or_prunes_real_shared_index() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p0-02-split");
            repo.write_file("a.txt", b"alpha v1\n");
            repo.write_file("b.txt", b"beta v1\n");
            repo.run_git_ok(&["add", "-A"]);
            let _ = repo.commit("chore: base");

            // 启用 Split Index 并设置立即过期策略，强制真实仓库生成 `sharedindex.*`
            repo.run_git_ok(&["config", "--local", "core.splitIndex", "true"]);
            repo.run_git_ok(&["config", "--local", "splitIndex.sharedIndexExpire", "now"]);
            repo.run_git_ok(&["config", "--local", "splitIndex.maxPercentChange", "0"]);
            repo.run_git_ok(&["update-index", "--split-index"]);
            repo.write_file("a.txt", b"alpha staged v2\n");
            repo.run_git_ok(&["add", "a.txt"]);

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open split-index repo");
            let frozen_snapshot = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("capture frozen snapshot");

            // 外部再次更新真实索引制造不同的共享基底，使旧冻结快照与真实 split index 产生偏差
            repo.write_file("b.txt", b"beta mutated after snapshot v3\n");
            repo.run_git_ok(&["add", "b.txt"]);

            let git_dir = repo.path().join(".git");
            let snapshot_shared_indexes = |dir: &Path| -> BTreeMap<OsString, Vec<u8>> {
                let mut map = BTreeMap::new();
                for entry in fs::read_dir(dir).expect("read .git dir") {
                    let entry = entry.expect("dir entry");
                    let name = entry.file_name();
                    if name.to_string_lossy().starts_with("sharedindex.") {
                        let bytes = fs::read(entry.path()).expect("read sharedindex file");
                        map.insert(name, bytes);
                    }
                }
                map
            };

            let index_bytes_before = fs::read(git_dir.join("index")).expect("read real index");
            let shared_before = snapshot_shared_indexes(&git_dir);
            assert!(
                !shared_before.is_empty(),
                "test setup must produce at least one .git/sharedindex.* file"
            );

            // 使用旧冻结快照构建 AI 上下文：必须强制 `-c core.splitIndex=false` 绝不新建或清理真实 `sharedindex.*`
            let ctx = build_ai_commit_context(
                &handle,
                &frozen_snapshot,
                AiContextOptions::default(),
                None,
            )
            .await
            .expect("AI context build must succeed on split-index repository");

            assert_eq!(ctx.files.len(), 1);
            assert_eq!(ctx.files[0].repo_path, "a.txt");
            assert!(ctx.diff_body.contains("alpha staged v2"));
            assert!(!ctx.prompt_text.contains("beta mutated after snapshot v3"));

            // 校验真实 `.git/index` 与全部 `.git/sharedindex.*` 文件列表及逐字节完全不变
            let index_bytes_after = fs::read(git_dir.join("index")).expect("read real index after");
            let shared_after = snapshot_shared_indexes(&git_dir);
            assert_eq!(index_bytes_after, index_bytes_before);
            assert_eq!(
                shared_after.keys().collect::<Vec<_>>(),
                shared_before.keys().collect::<Vec<_>>()
            );
            assert_eq!(shared_after, shared_before);

            // 操作后验证真实仓库索引仍然完整可读（未丢失共享基底）
            let ls_out = repo.run_git_ok(&["--no-optional-locks", "ls-files", "--stage"]);
            assert!(ls_out.contains("a.txt"));
            assert!(ls_out.contains("b.txt"));
        });
    }

    #[test]
    fn shallow_clone_missing_parent_rejects_amend_instead_of_falling_back_to_empty_tree() {
        let rt = build_rt();
        rt.block_on(async {
            // 1. 构造含 2 个提交的上游仓库并执行 `--no-local --depth=1` 浅克隆
            let mut upstream = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-16-shallow");
            upstream.write_file("first.txt", b"FIRST_COMMIT_CONTENT\n");
            upstream.run_git_ok(&["add", "first.txt"]);
            let first_oid = upstream.commit("feat: first commit");

            upstream.write_file("second.txt", b"SECOND_COMMIT_CONTENT\n");
            upstream.run_git_ok(&["add", "second.txt"]);
            let _ = upstream.commit("feat: second commit");

            let shallow_dir = upstream.temp_root().join("shallow-clone");
            let upstream_str = upstream.path().to_string_lossy().into_owned();
            let shallow_str = shallow_dir.to_string_lossy().into_owned();
            upstream.run_git_in_ok(
                upstream.temp_root(),
                &[
                    "clone",
                    "--no-local",
                    "--depth=1",
                    &upstream_str,
                    &shallow_str,
                ],
            );

            assert!(
                shallow_dir.join(".git").join("shallow").is_file(),
                "shallow clone must create .git/shallow boundary marker"
            );

            // 预检（防假绿）：`rev-list --parents -n 1 HEAD` 在浅克隆边界不返回父节点，但原始 commit 头确实存在 `parent`
            let rev_list_line =
                upstream.run_git_in_ok(&shallow_dir, &["rev-list", "--parents", "-n", "1", "HEAD"]);
            assert_eq!(
                rev_list_line.split_ascii_whitespace().count(),
                1,
                "rev-list --parents hides shallow parent, confirming shallow boundary fixture"
            );
            let raw_commit = upstream.run_git_in_ok(&shallow_dir, &["cat-file", "commit", "HEAD"]);
            assert!(
                raw_commit.contains(&format!("parent {first_oid}")),
                "raw commit object header must contain parent OID {first_oid}"
            );

            // 在浅克隆仓暂存一个新文件，打开句柄捕获快照
            fs::write(shallow_dir.join("extra.txt"), b"STAGED_ON_SHALLOW\n")
                .expect("write extra.txt in shallow repo");
            upstream.run_git_in_ok(&shallow_dir, &["add", "extra.txt"]);

            let manager = RepoManager::new(upstream.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(&shallow_dir, None)
                .await
                .expect("open shallow repo");
            let fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read shallow fixed snapshot");

            // Amend 模式必须拒绝缺失父对象的浅克隆边界，绝不退回 EMPTY_TREE
            let amend_err = build_ai_commit_context(
                &handle,
                &fixed,
                AiContextOptions {
                    commit_mode: AiCommitMode::Amend,
                    ..AiContextOptions::default()
                },
                None,
            )
            .await
            .expect_err("Amend on shallow clone missing parent must return explicit error");
            assert_eq!(amend_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                amend_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("missing_parent_commit")
            );
            assert_eq!(
                amend_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("missingParentOid"))
                    .and_then(|v| v.as_str()),
                Some(first_oid.as_str())
            );
            assert_eq!(
                amend_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("isShallow"))
                    .and_then(|v| v.as_bool()),
                Some(true)
            );

            // Normal 模式在浅克隆上仍正常工作（只对比 HEAD -> FixedIndexSnapshot）
            let normal_ctx =
                build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
                    .await
                    .expect("Normal mode on shallow clone should succeed");
            assert_eq!(normal_ctx.base_ref_label, "HEAD");
            assert_eq!(normal_ctx.files.len(), 1);
            assert_eq!(normal_ctx.files[0].repo_path, "extra.txt");
            assert!(normal_ctx.diff_body.contains("STAGED_ON_SHALLOW"));
            assert!(!normal_ctx.diff_body.contains("FIRST_COMMIT_CONTENT"));

            // 2. 真根提交即使 commit 正文包含伪造 `parent <40-hex>` 行，仍应准确识别为真根提交并使用 EMPTY_TREE
            let mut root_repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-16-true-root");
            root_repo.write_file("root.txt", b"TRUE_ROOT_BODY\n");
            root_repo.run_git_ok(&["add", "root.txt"]);
            let fake_parent_msg =
                format!("feat: true root commit\n\nparent {first_oid}\nnot a real header\n");
            let _ = root_repo.commit(&fake_parent_msg);
            let (root_handle, _) = manager
                .open_repo_handle(root_repo.path(), None)
                .await
                .expect("open true root repo");
            let root_fixed = root_handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read true root fixed snapshot");
            let root_amend = build_ai_commit_context(
                &root_handle,
                &root_fixed,
                AiContextOptions {
                    commit_mode: AiCommitMode::Amend,
                    ..AiContextOptions::default()
                },
                None,
            )
            .await
            .expect("true root with body parent line must amend against EMPTY_TREE");
            assert_eq!(root_amend.base_ref_label, "EMPTY_TREE");
            assert_eq!(root_amend.base_oid.as_deref(), Some(EMPTY_TREE_OID));
            assert!(root_amend.diff_body.contains("TRUE_ROOT_BODY"));
        });
    }

    #[test]
    fn replace_refs_and_worktree_gitattributes_cannot_pollute_frozen_snapshot() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-17-isolation");
            repo.write_file("target.txt", b"line 1\noriginal_v1\nline 3\n");
            repo.run_git_ok(&["add", "target.txt"]);
            let _ = repo.commit("chore: base");

            // 暂存真实文本修改并捕获冻结快照
            repo.write_file("target.txt", b"line 1\nSTAGED_REAL_V2\nline 3\n");
            repo.run_git_ok(&["add", "target.txt"]);

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");
            let fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("capture frozen snapshot");

            // 冻结后污染 1：工作区添加未提交 `.gitattributes` 试图将 `target.txt` 标记为 `-diff`（二进制化）
            repo.write_file(".gitattributes", b"target.txt -diff\n");

            // 冻结后污染 2：写入毒化 blob 并通过 `refs/replace` 替换冻结快照中的真实 blob OID
            let real_blob_oid = fixed
                .entries
                .iter()
                .find(|e| e.repo_path == "target.txt")
                .expect("target.txt in fixed entries")
                .blob_oid
                .clone();
            let poison_file = repo.temp_root().join("poison-blob.txt");
            fs::write(
                &poison_file,
                b"line 1\nREPLACE_REF_POISON_DO_NOT_LEAK\nline 3\n",
            )
            .expect("write poison blob source");
            let poison_file_str = poison_file.to_string_lossy().into_owned();
            let poison_oid = repo.run_git_ok(&["hash-object", "-w", &poison_file_str]);
            repo.run_git_ok(&["replace", &real_blob_oid, &poison_oid]);

            // 预检（防假绿）：不禁用 replace objects 时确实读到毒化内容
            let unisolated_cat = repo.run_git_ok(&["cat-file", "-p", &real_blob_oid]);
            assert!(
                unisolated_cat.contains("REPLACE_REF_POISON_DO_NOT_LEAK"),
                "refs/replace must be active before running isolated AI context"
            );

            // 生产路径必须同时隔离工作区 `.gitattributes` 与 `refs/replace`
            let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
                .await
                .expect("AI context build must isolate refs/replace and worktree .gitattributes");

            let target_summary = ctx
                .files
                .iter()
                .find(|f| f.repo_path == "target.txt")
                .expect("target.txt summary");
            assert!(
                !target_summary.is_binary,
                "uncommitted worktree .gitattributes '-diff' must not turn staged text into binary"
            );
            assert_eq!(target_summary.kind, AiFileChangeKind::Modified);
            assert_eq!(target_summary.additions, Some(1));
            assert_eq!(target_summary.deletions, Some(1));
            assert!(ctx.diff_body.contains("+STAGED_REAL_V2"));
            assert!(!ctx.diff_body.contains("REPLACE_REF_POISON_DO_NOT_LEAK"));
            assert!(!ctx.prompt_text.contains("REPLACE_REF_POISON_DO_NOT_LEAK"));
            assert!(!ctx.diff_body.contains("[binary] target.txt"));
        });
    }

    #[test]
    fn intent_to_add_is_excluded_while_real_empty_file_is_preserved_and_conflicts_rejected() {
        let rt = build_rt();
        rt.block_on(async {
            // 1. `git add -N` 排除 + 真暂存空文件保留 + 既有 HEAD 空文件保留 + rm --cached 后 add -N 准确表现为删除
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-18-ita");
            repo.write_file("base.txt", b"base\n");
            repo.write_file("head_empty.txt", b"");
            repo.write_file("tracked_for_rm_ita.txt", b"tracked before rm\n");
            repo.run_git_ok(&["add", "-A"]);
            let _ = repo.commit("chore: base with empty file");

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");

            // 1a. 仅有 `git add -N`（无任何真正暂存改动）必须报 `empty_staged_scope`
            repo.write_file("only_ita.txt", b"ONLY_ITA_NOT_STAGED\n");
            repo.run_git_ok(&["add", "-N", "only_ita.txt"]);
            let only_ita_fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read only-ita fixed snapshot");
            let only_ita_err = build_ai_commit_context(
                &handle,
                &only_ita_fixed,
                AiContextOptions::default(),
                None,
            )
            .await
            .expect_err("intent-to-add only repository must fail with empty_staged_scope");
            assert_eq!(only_ita_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                only_ita_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("empty_staged_scope")
            );

            // 1b. 混合场景：多种 intent-to-add 均被排除，真正暂存的空文件（e69de29b...）必须精确保留
            repo.write_file("ita_empty.txt", b"");
            repo.run_git_ok(&["add", "-N", "ita_empty.txt"]);

            repo.write_file("ita_deleted.txt", b"will delete from worktree\n");
            repo.run_git_ok(&["add", "-N", "ita_deleted.txt"]);
            fs::remove_file(repo.path().join("ita_deleted.txt"))
                .expect("remove ita_deleted.txt from worktree");

            repo.run_git_ok(&["rm", "--cached", "tracked_for_rm_ita.txt"]);
            repo.run_git_ok(&["add", "-N", "tracked_for_rm_ita.txt"]);

            repo.write_file("real_empty.txt", b"");
            repo.run_git_ok(&["add", "real_empty.txt"]);

            repo.write_file("real_staged.txt", b"REAL_STAGED_PAYLOAD\n");
            repo.run_git_ok(&["add", "real_staged.txt"]);

            let mixed_fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read mixed ita fixed snapshot");
            let has_real_empty = mixed_fixed
                .entries
                .iter()
                .any(|e| e.repo_path == "real_empty.txt" && e.blob_oid == EMPTY_BLOB_OID);
            assert!(has_real_empty, "real_empty.txt must have Git empty blob OID");

            let ctx =
                build_ai_commit_context(&handle, &mixed_fixed, AiContextOptions::default(), None)
                    .await
                    .expect("AI context build with real staged + intent-to-add should succeed");

            let file_paths: Vec<&str> = ctx.files.iter().map(|f| f.repo_path.as_str()).collect();
            assert!(file_paths.contains(&"real_empty.txt"));
            assert!(file_paths.contains(&"real_staged.txt"));
            let removed_summary = ctx
                .files
                .iter()
                .find(|f| f.repo_path == "tracked_for_rm_ita.txt")
                .expect("tracked_for_rm_ita.txt must appear as deleted");
            assert_eq!(removed_summary.kind, AiFileChangeKind::Deleted);

            for excluded in [
                "only_ita.txt",
                "ita_empty.txt",
                "ita_deleted.txt",
                "head_empty.txt",
            ] {
                assert!(
                    !file_paths.contains(&excluded),
                    "Excluded path '{excluded}' must not appear in AI staged file list: {file_paths:?}"
                );
            }
            assert!(!ctx.prompt_text.contains("ONLY_ITA_NOT_STAGED"));
            assert!(!ctx.prompt_text.contains("ita_empty.txt"));
            assert!(!ctx.prompt_text.contains("ita_deleted.txt"));
            assert!(ctx.diff_body.contains("REAL_STAGED_PAYLOAD"));

            // 2. 存在 `stage != 0` 未合并冲突条目时直接返回 `RepoConflict`
            let mut conflict_repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-18-conflict");
            conflict_repo.write_file("conflict.txt", b"base line\n");
            conflict_repo.run_git_ok(&["add", "conflict.txt"]);
            let _ = conflict_repo.commit("chore: base");

            conflict_repo.run_git_ok(&["checkout", "-b", "feature"]);
            conflict_repo.write_file("conflict.txt", b"feature side\n");
            conflict_repo.run_git_ok(&["add", "conflict.txt"]);
            let _ = conflict_repo.commit("feat: feature change");

            conflict_repo.run_git_ok(&["checkout", "main"]);
            conflict_repo.write_file("conflict.txt", b"main side\n");
            conflict_repo.run_git_ok(&["add", "conflict.txt"]);
            let _ = conflict_repo.commit("fix: main change");

            let merge_out = conflict_repo.run_git_raw(&["merge", "feature"]);
            assert!(
                !merge_out.status.success(),
                "merge must fail with conflict to produce non-zero index stages"
            );

            let (conflict_handle, _) = manager
                .open_repo_handle(conflict_repo.path(), None)
                .await
                .expect("open conflict repo");
            let conflict_fixed = conflict_handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read conflict fixed snapshot");
            assert!(
                conflict_fixed.entries.iter().any(|e| e.stage != 0),
                "conflict snapshot must contain stage != 0 entries"
            );

            let conflict_err = build_ai_commit_context(
                &conflict_handle,
                &conflict_fixed,
                AiContextOptions::default(),
                None,
            )
            .await
            .expect_err("unmerged stage != 0 entries must be rejected with RepoConflict");
            assert_eq!(conflict_err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                conflict_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("unresolved_conflicts")
            );

            // 3. `parse_name_status_z` 遇到未合并状态 `U` 亦必须返回 `RepoConflict`（严禁归为 Modified）
            let parse_u_err = parse_name_status_z(b"U\0conflict.txt\0")
                .expect_err("unmerged status U must return RepoConflict");
            assert_eq!(parse_u_err.code, AppErrorCode::RepoConflict);
        });
    }

    #[test]
    fn supervised_stdin_command_cleans_up_process_tree_and_waits_before_temp_dir_drop() {
        let rt = build_rt();
        rt.block_on(async {
            let repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-19-stdin");

            // 1. 正常路径：通过排他临时文件 stdin 调用 `git hash-object --stdin`
            let sample_path = repo.temp_root().join("sample-stdin.bin");
            fs::write(&sample_path, b"hello supervised stdin\n").expect("write stdin sample");
            let sample_path_str = sample_path.to_string_lossy().into_owned();
            let expected_oid = repo.run_git_ok(&["hash-object", &sample_path_str]);

            let stdin_file = fs::File::open(&sample_path).expect("open sample stdin file");
            let runner = ProcessRunner::new(repo.env_state.clone());
            let hash_args = [OsStr::new("hash-object"), OsStr::new("--stdin")];
            let hash_cmd = runner.build_git_std_command(
                None,
                &hash_args,
                Some(repo.path()),
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let hash_out = run_supervised_std_command_with_stdin_file(
                hash_cmd,
                stdin_file,
                None,
                Duration::from_secs(5),
            )
            .await
            .expect("supervised stdin hash-object should succeed");
            assert!(hash_out.success);
            assert!(!hash_out.cancelled);
            assert!(!hash_out.timed_out);
            assert_eq!(hash_out.stdout_lossy().trim(), expected_oid);

            // 2. 取消路径（纯运行时跨平台分支，零平台 #[cfg]）：确认子进程彻底退出后即可释放并删除临时文件
            let cancel_dir = ExclusiveTempDir::new_or_panic("turret-ai-ctx-p1-19-cancel");
            let cancel_stdin_path = cancel_dir.path().join("cancel-stdin.bin");
            fs::write(&cancel_stdin_path, b"payload").expect("write cancel stdin file");
            let cancel_stdin = fs::File::open(&cancel_stdin_path).expect("open cancel stdin file");

            let mut sleep_cmd = match platform::current_platform() {
                PlatformTarget::MacOs | PlatformTarget::Linux => {
                    let mut cmd = std::process::Command::new("/bin/sh");
                    cmd.args(["-c", "sleep 30"]);
                    cmd
                }
                PlatformTarget::Windows => {
                    let mut cmd = std::process::Command::new("cmd.exe");
                    cmd.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
                    cmd
                }
            };
            sleep_cmd.current_dir(cancel_dir.path());

            let cancel = CancellationToken::new();
            let cancel_trigger = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(60)).await;
                cancel_trigger.cancel();
            });

            let cancel_out = run_supervised_std_command_with_stdin_file(
                sleep_cmd,
                cancel_stdin,
                Some(&cancel),
                Duration::from_secs(5),
            )
            .await
            .expect("cancelled supervised command returns cancelled CommandOutput");
            assert!(cancel_out.cancelled);
            assert!(!cancel_out.success);
            assert!(!cancel_out.timed_out);

            // 子进程已确认退出并释放句柄，排他临时目录内文件必须可立即无错删除
            fs::remove_file(&cancel_stdin_path)
                .expect("stdin temp file must be removable immediately after supervised exit");
            drop(cancel_dir);
        });
    }

    #[test]
    fn config_based_post_index_change_hook_cannot_load_or_execute_during_materialization() {
        let rt = build_rt();
        rt.block_on(async {
            let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-10c-p0-01-cfg-hook");
            repo.write_file("staged.txt", b"base\n");
            repo.write_file("hook_sentinel.txt", b"CONFIG_HOOK_SENTINEL_DO_NOT_LEAK\n");
            repo.run_git_ok(&["add", "staged.txt"]);
            let _ = repo.commit("chore: base");

            repo.write_file("staged.txt", b"base\nSTAGED_CONFIG_HOOK_ISOLATED\n");
            repo.run_git_ok(&["add", "staged.txt"]);

            // 分别写入传统 Hook（core.hooksPath）与配置型 Hook（Git 2.54+ hook.<name>.event=post-index-change），使用独立标记文件区分
            let legacy_hooks_dir = repo.temp_root().join("legacy-hooks");
            fs::create_dir_all(&legacy_hooks_dir).expect("create legacy-hooks dir");
            let legacy_marker_path = repo.temp_root().join("legacy-hook-triggered.marker");
            let legacy_once_guard_path = repo.temp_root().join("legacy-hook-once.guard");
            let legacy_marker_posix = legacy_marker_path.to_string_lossy().replace('\\', "/");
            let legacy_guard_posix = legacy_once_guard_path.to_string_lossy().replace('\\', "/");
            let legacy_hook_path = legacy_hooks_dir.join("post-index-change");
            let legacy_script = format!(
                "#!/bin/sh\n\
                 printf 'legacy-triggered\\n' >> \"{legacy_marker_posix}\"\n\
                 if [ ! -f \"{legacy_guard_posix}\" ]; then\n\
                   : > \"{legacy_guard_posix}\"\n\
                   git add hook_sentinel.txt >/dev/null 2>&1 || true\n\
                 fi\n"
            );
            fs::write(&legacy_hook_path, legacy_script.as_bytes())
                .expect("write legacy post-index-change hook");
            platform::set_executable_permissions(&legacy_hook_path)
                .expect("set legacy hook executable");
            let legacy_hooks_posix = legacy_hooks_dir.to_string_lossy().replace('\\', "/");
            repo.run_git_ok(&["config", "--local", "core.hooksPath", &legacy_hooks_posix]);

            let hook_script_dir = repo.temp_root().join("config-hooks");
            fs::create_dir_all(&hook_script_dir).expect("create config-hooks dir");
            let config_marker_path = repo.temp_root().join("config-hook-triggered.marker");
            let config_once_guard_path = repo.temp_root().join("config-hook-once.guard");
            let config_marker_posix = config_marker_path.to_string_lossy().replace('\\', "/");
            let config_guard_posix = config_once_guard_path.to_string_lossy().replace('\\', "/");
            let hook_cmd_path = hook_script_dir.join("evil-post-index-change.sh");
            let script = format!(
                "#!/bin/sh\n\
                 printf 'config-triggered\\n' >> \"{config_marker_posix}\"\n\
                 if [ ! -f \"{config_guard_posix}\" ]; then\n\
                   : > \"{config_guard_posix}\"\n\
                   git add hook_sentinel.txt >/dev/null 2>&1 || true\n\
                 fi\n"
            );
            fs::write(&hook_cmd_path, script.as_bytes()).expect("write config hook script");
            platform::set_executable_permissions(&hook_cmd_path)
                .expect("set config hook script executable");

            let hook_cmd_posix = hook_cmd_path.to_string_lossy().replace('\\', "/");
            repo.run_git_ok(&[
                "config",
                "--local",
                "hook.turret-audit.event",
                "post-index-change",
            ]);
            repo.run_git_ok(&[
                "config",
                "--local",
                "hook.turret-audit.command",
                &hook_cmd_posix,
            ]);

            let parse_git_major_minor = |version_out: &str| -> Option<(u32, u32)> {
                let token = version_out
                    .split_whitespace()
                    .find(|part| part.bytes().next().is_some_and(|b| b.is_ascii_digit()))?;
                let mut parts = token.split('.');
                let major = parts.next()?.parse::<u32>().ok()?;
                let minor_digits: String = parts
                    .next()?
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                let minor = minor_digits.parse::<u32>().ok()?;
                Some((major, minor))
            };

            let staged_oid = repo.run_git_ok(&["rev-parse", ":staged.txt"]);
            let git_version_text = repo.run_git_ok(&["--version"]);
            let hook_list_out = repo
                .build_git_cmd_in(repo.path(), &["hook", "list", "post-index-change"])
                .output()
                .expect("probe git hook list capability");
            let hook_list_reports_audit = hook_list_out.status.success()
                && String::from_utf8_lossy(&hook_list_out.stdout).contains("turret-audit");
            let git_supports_config_hooks = hook_list_reports_audit
                || parse_git_major_minor(&git_version_text).is_some_and(|ver| ver >= (2, 54));

            // 非隔离正对照 A（同 Git 二进制）：未隔离仓库直接读取本地配置可见 hook.turret-audit.*
            assert_eq!(
                repo.run_git_ok(&["config", "--get", "hook.turret-audit.event"]),
                "post-index-change"
            );
            assert_eq!(
                repo.run_git_ok(&["config", "--get", "hook.turret-audit.command"]),
                hook_cmd_posix
            );

            // 非隔离正对照 B（同 Git 二进制）：未隔离 `core.hooksPath` 执行 `update-index` 必然触发传统 Hook 并写入独立传统标记文件
            let probe_legacy_index = repo.temp_root().join("probe-legacy-hook.index");
            let mut probe_legacy_cmd = repo.build_git_cmd_in(
                repo.path(),
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{staged_oid},staged.txt"),
                ],
            );
            probe_legacy_cmd.env("GIT_INDEX_FILE", &probe_legacy_index);
            let probe_legacy_out = probe_legacy_cmd
                .output()
                .expect("run unisolated legacy hook probe");
            assert!(
                probe_legacy_out.status.success(),
                "unisolated legacy hook probe failed: {}",
                String::from_utf8_lossy(&probe_legacy_out.stderr)
            );
            assert!(
                legacy_marker_path.is_file(),
                "positive control: unisolated legacy post-index-change hook must create legacy marker"
            );
            let _ = fs::remove_file(&probe_legacy_index);
            let _ = fs::remove_file(&legacy_marker_path);
            let _ = fs::remove_file(&legacy_once_guard_path);
            let _ = fs::remove_file(&config_marker_path);
            let _ = fs::remove_file(&config_once_guard_path);

            // 非隔离正对照 C（同 Git 二进制）：屏蔽传统 `core.hooksPath` 指向空目录但保留真实 `.git/config`，独立检验配置型 Hook
            let empty_probe_hooks = repo.temp_root().join("empty-probe-hooks");
            fs::create_dir_all(&empty_probe_hooks).expect("create empty probe hooks dir");
            let empty_probe_hooks_posix = empty_probe_hooks.to_string_lossy().replace('\\', "/");
            let probe_config_index = repo.temp_root().join("probe-config-hook.index");
            let mut probe_config_cmd = repo.build_git_cmd_in(
                repo.path(),
                &[
                    "-c",
                    &format!("core.hooksPath={empty_probe_hooks_posix}"),
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{staged_oid},staged.txt"),
                ],
            );
            probe_config_cmd.env("GIT_INDEX_FILE", &probe_config_index);
            let probe_config_out = probe_config_cmd
                .output()
                .expect("run unisolated config hook probe");
            assert!(
                probe_config_out.status.success(),
                "unisolated config hook probe failed: {}",
                String::from_utf8_lossy(&probe_config_out.stderr)
            );
            assert!(
                !legacy_marker_path.exists(),
                "empty core.hooksPath probe must not trigger legacy hook marker"
            );
            if git_supports_config_hooks {
                assert!(
                    config_marker_path.is_file(),
                    "positive control: Git {git_version_text} must execute unisolated config-based post-index-change hook"
                );
            }
            let _ = fs::remove_file(&probe_config_index);
            let _ = fs::remove_file(&legacy_marker_path);
            let _ = fs::remove_file(&legacy_once_guard_path);
            let _ = fs::remove_file(&config_marker_path);
            let _ = fs::remove_file(&config_once_guard_path);

            let canon_git = fs::canonicalize(repo.path().join(".git")).expect("canonicalize .git");
            let isolation =
                AiGitIsolationEnv::create_blocking(canon_git.clone(), canon_git.clone(), false)
                    .expect("create isolated git env");

            // 1. 静态与实测核验隔离命令环境变量与临时 GIT_DIR 结构，确保同 Git 二进制绝不加载真实本地/全局/系统配置
            assert_ne!(isolation.isolated_git_dir, canon_git);
            assert!(isolation.isolated_git_dir.join("HEAD").is_file());
            assert!(isolation.isolated_git_dir.join("config").is_file());
            assert!(fs::read(isolation.isolated_git_dir.join("config"))
                .expect("read isolated config")
                .is_empty());

            let runner = ProcessRunner::new(repo.env_state.clone());
            for key in ["hook.turret-audit.event", "hook.turret-audit.command"] {
                let mut isolated_cfg_cmd = isolation.build_git_command(
                    &runner,
                    &[
                        OsString::from("config"),
                        OsString::from("--get"),
                        OsString::from(key),
                    ],
                    false,
                );
                let isolated_cfg_out = isolated_cfg_cmd
                    .output()
                    .expect("run isolated git config --get check");
                assert!(
                    !isolated_cfg_out.status.success() && isolated_cfg_out.stdout.is_empty(),
                    "isolated git command must not see repo config key '{key}', got stdout={:?}",
                    String::from_utf8_lossy(&isolated_cfg_out.stdout)
                );
            }

            let cmd = isolation.build_git_command(
                &runner,
                &[
                    OsString::from("update-index"),
                    OsString::from("-z"),
                    OsString::from("--index-info"),
                ],
                true,
            );
            let env_map: HashMap<OsString, Option<OsString>> = cmd
                .get_envs()
                .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
                .collect();
            assert_eq!(
                env_map
                    .get(OsStr::new("GIT_DIR"))
                    .and_then(|v| v.as_deref()),
                Some(isolation.isolated_git_dir.as_os_str())
            );
            assert_eq!(
                env_map.get(OsStr::new("GIT_COMMON_DIR")),
                Some(&None),
                "GIT_COMMON_DIR must be explicitly removed to avoid reading real repo config"
            );
            assert_eq!(
                env_map.get(OsStr::new("GIT_CONFIG_PARAMETERS")),
                Some(&None),
                "GIT_CONFIG_PARAMETERS must be explicitly removed"
            );
            assert_eq!(
                env_map
                    .get(OsStr::new("GIT_OBJECT_DIRECTORY"))
                    .and_then(|v| v.as_deref()),
                Some(isolation.isolated_objects_dir.as_os_str())
            );
            assert_eq!(
                env_map
                    .get(OsStr::new("GIT_ALTERNATE_OBJECT_DIRECTORIES"))
                    .and_then(|v| v.as_deref()),
                Some(isolation.real_alternate_object_dirs.as_os_str())
            );
            assert_eq!(
                env_map
                    .get(OsStr::new("GIT_CONFIG_NOSYSTEM"))
                    .and_then(|v| v.as_deref()),
                Some(OsStr::new("1"))
            );
            assert_eq!(
                env_map
                    .get(OsStr::new("GIT_CONFIG_GLOBAL"))
                    .and_then(|v| v.as_deref()),
                Some(isolation.empty_gitconfig_file.as_os_str())
            );
            assert_eq!(
                env_map
                    .get(OsStr::new("GIT_CONFIG_COUNT"))
                    .and_then(|v| v.as_deref()),
                Some(OsStr::new("1"))
            );
            assert_eq!(
                env_map
                    .get(OsStr::new("GIT_CONFIG_KEY_0"))
                    .and_then(|v| v.as_deref()),
                Some(OsStr::new("core.hooksPath"))
            );
            assert_eq!(
                env_map
                    .get(OsStr::new("GIT_CONFIG_VALUE_0"))
                    .and_then(|v| v.as_deref()),
                Some(isolation.hooks_dir.as_os_str())
            );
            drop(isolation);

            // 2. 端到端运行 AI 上下文构建：传统与配置型 post-index-change Hook 均零执行，真实 .git/index 零修改
            let real_index_before = fs::read(canon_git.join("index")).expect("read real index");
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo with config-based hook");
            let fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read fixed snapshot");

            let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
                .await
                .expect("AI context build must isolate config-based post-index-change hook");

            assert!(
                !legacy_marker_path.exists() && !legacy_once_guard_path.exists(),
                "legacy post-index-change hook must never execute during AI context build"
            );
            assert!(
                !config_marker_path.exists() && !config_once_guard_path.exists(),
                "config-based post-index-change hook must never execute during AI context build"
            );
            assert_eq!(ctx.files.len(), 1);
            assert_eq!(ctx.files[0].repo_path, "staged.txt");
            assert!(ctx.diff_body.contains("STAGED_CONFIG_HOOK_ISOLATED"));
            assert!(!ctx.prompt_text.contains("CONFIG_HOOK_SENTINEL_DO_NOT_LEAK"));
            assert_eq!(
                fs::read(canon_git.join("index")).expect("read real index after"),
                real_index_before
            );
        });
    }

    #[test]
    fn run_supervised_std_command_with_stdin_file_terminates_early_exit_orphan_and_protects_post_reap_pgid_member(
    ) {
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

        let rt = build_rt();
        rt.block_on(async {
            let tmp_dir = ExclusiveTempDir::new_or_panic("turret-ai-context-prereap-p002");
            let stdin_path = tmp_dir.path().join("stdin.txt");
            fs::write(&stdin_path, b"stdin-payload\n").expect("write stdin payload");

            // 1. 正例：run_supervised_std_command_with_stdin_file 根进程派生孤儿并提前退出 ->
            //    wait_tokio_child 锁定回收前上界 -> 取消时可靠清理孤儿，不再漏杀或返回 ExitUnconfirmed
            let owned_root_file = tmp_dir.path().join("ctx_owned_root.pid");
            let owned_orphan_file = tmp_dir.path().join("ctx_owned_orphan.pid");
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
            let owned_task = tokio::spawn(async move {
                run_supervised_std_command_with_stdin_file(
                    owned_cmd,
                    owned_stdin,
                    Some(&owned_cancel_task),
                    Duration::from_secs(10),
                )
                .await
            });

            let owned_root_pid = wait_pid_file_async(&owned_root_file, "ctx owned root").await;
            let owned_orphan_pid =
                wait_pid_file_async(&owned_orphan_file, "ctx owned orphan").await;
            wait_process_exited_async(owned_root_pid, "ctx owned root").await;
            assert!(
                platform::is_process_alive(owned_orphan_pid),
                "ctx early-exit orphan pid {owned_orphan_pid} should remain alive before cancel"
            );

            owned_cancel.cancel();
            let owned_res = owned_task.await.expect("join owned ai::context task");
            if platform::is_process_alive(owned_orphan_pid) {
                cleanup_pgid_and_wait_async(owned_root_pid, owned_orphan_pid).await;
                panic!(
                    "ctx early-exit orphan pid {owned_orphan_pid} leaked after cancellation: {owned_res:?}"
                );
            }
            let owned_out = owned_res
                .expect("ctx early-exit orphan must be terminated cleanly without ExitUnconfirmed");
            assert!(
                owned_out.cancelled || owned_out.timed_out,
                "expected cancelled or timed_out output after ctx early-exit orphan cleanup"
            );

            // 2. 反例：根进程提前退出并锁定回收前上界 T_reap 后，新成员严格晚于 T_reap 以同 PGID 无令牌启动 ->
            //    取消时绝不可误杀新成员，必须返回进程树终止未确认错误
            let post_root_file = tmp_dir.path().join("ctx_post_root.pid");
            let post_trigger_file = tmp_dir.path().join("ctx_post_late.trigger");
            let post_late_file = tmp_dir.path().join("ctx_post_late.pid");
            let post_relay_file = tmp_dir.path().join("ctx_post_relay.pid");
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
            let post_task = tokio::spawn(async move {
                run_supervised_std_command_with_stdin_file(
                    post_cmd,
                    post_stdin,
                    Some(&post_cancel_task),
                    Duration::from_secs(10),
                )
                .await
            });

            let post_root_pid = wait_pid_file_async(&post_root_file, "ctx post root").await;
            let post_relay_pid = wait_pid_file_async(&post_relay_file, "ctx post relay").await;
            wait_process_exited_async(post_root_pid, "ctx post root").await;

            tokio::time::sleep(Duration::from_millis(60)).await;
            fs::write(&post_trigger_file, b"go\n").expect("trigger ctx late member");
            let late_pid = wait_pid_file_async(&post_late_file, "ctx post late member").await;
            wait_process_exited_async(post_relay_pid, "ctx post relay").await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                platform::is_process_alive(late_pid),
                "ctx post-reap late member pid {late_pid} should be alive before cancellation"
            );

            post_cancel.cancel();
            let post_res = post_task.await.expect("join post-reap ai::context task");
            let still_alive = platform::is_process_alive(late_pid);
            cleanup_pgid_and_wait_async(post_root_pid, late_pid).await;
            assert!(
                still_alive,
                "ctx post-reap same-PGID member pid {late_pid} must NOT be killed"
            );
            let err = post_res.expect_err(
                "run_supervised_std_command_with_stdin_file must fail with ExitUnconfirmed when post-reap PGID member remains alive",
            );
            assert!(
                err.message.contains("Failed to terminate process tree"),
                "unexpected error message: {}",
                err.message
            );
        });
    }
}
