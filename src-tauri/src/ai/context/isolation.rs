use super::*;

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
pub(super) struct AiGitIsolationEnv {
    temp_dir: ExclusiveTempDir,
    pub(super) hooks_dir: PathBuf,
    empty_worktree_dir: PathBuf,
    empty_attributes_file: PathBuf,
    pub(super) empty_gitconfig_file: PathBuf,
    pub(super) isolated_git_dir: PathBuf,
    pub(super) isolated_objects_dir: PathBuf,
    pub(super) real_alternate_object_dirs: OsString,
    index_path: PathBuf,
    canonical_git_dir: PathBuf,
    canonical_common_dir: PathBuf,
}

impl AiGitIsolationEnv {
    /// 在系统临时目录中排他创建彻底隔离的临时 `GIT_DIR`、空 hooks 目录、空工作树、空配置与空属性文件
    pub(super) fn create_blocking(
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

    pub(super) fn temp_root(&self) -> &Path {
        self.temp_dir.path()
    }

    /// 检查仓库是否存在浅克隆边界标记文件 `shallow`
    pub(super) fn is_shallow_repo(&self) -> bool {
        self.canonical_git_dir.join("shallow").is_file()
            || (self.canonical_common_dir != self.canonical_git_dir
                && self.canonical_common_dir.join("shallow").is_file())
    }

    /// 构造带全套隔离参数与环境变量的跨平台 Git 命令（彻底隔离本地/全局/系统配置与配置型 Hook）
    pub(super) fn build_git_command(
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
