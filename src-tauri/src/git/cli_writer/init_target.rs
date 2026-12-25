//! 仓库初始化目标路径解析与校验：目标条目检查及默认分支名验证。

use super::branch_validate::validate_branch_name_lexical;
use super::clone_registry::{
    build_target_mutex_key, ensure_no_bare_repo_or_git_metadata_in_ancestors, is_bare_git_repo_dir,
};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::ipc::AppError;
use crate::platform;
use crate::platform::{AuthMode, PathResolutionMode, PlatformTarget};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// 解析并校验后的初始化/克隆目标路径结构
#[derive(Debug, Clone)]
pub(super) struct ResolvedRepoTarget {
    pub(super) target_path: PathBuf,
    pub(super) canonical_parent: PathBuf,
    pub(super) canonical_existing_ancestor: PathBuf,
    pub(super) parent_exists: bool,
    pub(super) leaf_name: String,
    pub(super) mutex_key: String,
}

/// 校验并规范化仓库初始化/克隆目标路径：
/// - 非空校验使用 `trim()`，真正的路径解析、互斥键与磁盘操作原样保留原始路径（不静默裁剪前后空格）；
/// - 拒绝空路径、控制字符、`..` 上级目录穿越、`.git` 路径段与根路径；
/// - 拒绝目标路径自身为符号链接或中间路径穿越损坏符号链接；
/// - 对最近存在的规范祖先及其全部父级执行裸仓库/Git 管理区边界检查；
/// - 按实际文件系统大小写语义建立目标互斥键；
/// - `allow_existing_empty_dir == false` 时拒绝任何既有文件/目录；`true` 时仅允许已存在的空普通目录且非 Git 仓库。
pub(super) fn resolve_and_validate_repo_target_path(
    raw_target_path: &str,
    allow_existing_empty_dir: bool,
) -> Result<ResolvedRepoTarget, AppError> {
    if raw_target_path.trim().is_empty() {
        return Err(AppError::invalid_input("Target path must not be empty"));
    }
    if raw_target_path.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "Target path must not contain control characters",
        ));
    }

    // 保留原始路径（含合法前导/尾随空格），绝不静默裁剪
    let raw_path = Path::new(raw_target_path);
    for comp in raw_path.components() {
        match comp {
            Component::ParentDir => {
                return Err(AppError::invalid_input(
                    "Target path must not contain parent-directory traversal ('..')",
                ));
            }
            Component::Normal(seg) => {
                if seg.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                    return Err(AppError::invalid_input(
                        "Target path must not target or reside inside a .git directory",
                    ));
                }
                // Windows Win32 路径 API 会静默吞掉路径段尾随空格，无法忠实保留时明确拒绝
                if platform::current_platform() == PlatformTarget::Windows
                    && seg.to_str().is_some_and(|s| s.ends_with(' '))
                {
                    return Err(AppError::invalid_input(
                        "Windows target path components must not end with trailing spaces",
                    ));
                }
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }

    let abs_raw = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        let cwd = std::env::current_dir().map_err(|err| {
            AppError::io_error(format!(
                "Failed resolving current working directory for target path: {err}"
            ))
        })?;
        cwd.join(raw_path)
    };

    // 去除冗余 `.` 分段，保持精确路径结构
    let mut cleaned_abs = PathBuf::new();
    for comp in abs_raw.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(AppError::invalid_input(
                    "Target path must not contain parent-directory traversal ('..')",
                ));
            }
            other => cleaned_abs.push(other.as_os_str()),
        }
    }

    let leaf_os = match cleaned_abs.components().next_back() {
        Some(Component::Normal(seg)) if !seg.is_empty() => seg.to_os_string(),
        _ => {
            return Err(AppError::invalid_input(
                "Target path must specify a valid directory name",
            ));
        }
    };
    if leaf_os.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
        return Err(AppError::invalid_input(
            "Target path leaf directory must not be '.git'",
        ));
    }

    let parent_raw = cleaned_abs
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| AppError::invalid_input("Target path must have a valid parent directory"))?;

    // 首先基于未跟随的原始路径检查目标自身是否为符号链接或非法既有路径
    inspect_target_path_entry(&cleaned_abs, allow_existing_empty_dir)?;

    // 向上定位最近已存在的祖先目录并规范化，拒绝路径中存在损坏符号链接或非目录父路径
    let mut cursor = parent_raw.to_path_buf();
    let mut uncreated_suffix: Vec<OsString> = Vec::new();
    while !cursor.exists() {
        if let Ok(meta) = fs::symlink_metadata(&cursor) {
            if meta.file_type().is_symlink() {
                return Err(AppError::invalid_input(format!(
                    "Target path traverses a broken symbolic link at '{}'",
                    cursor.display()
                )));
            }
        }
        let Some(name) = cursor.file_name() else {
            return Err(AppError::io_error(format!(
                "Target path parent root is inaccessible: '{}'",
                parent_raw.display()
            )));
        };
        uncreated_suffix.push(name.to_os_string());
        let Some(next_parent) = cursor.parent() else {
            return Err(AppError::io_error(format!(
                "Target path has no accessible ancestor directory: '{}'",
                parent_raw.display()
            )));
        };
        cursor = next_parent.to_path_buf();
    }

    let existing_meta = fs::metadata(&cursor).map_err(|err| {
        AppError::io_error(format!(
            "Failed inspecting target ancestor directory '{}': {err}",
            cursor.display()
        ))
    })?;
    if !existing_meta.is_dir() {
        return Err(AppError::invalid_input(format!(
            "Target parent path '{}' is not a directory",
            cursor.display()
        )));
    }

    let canonical_existing_ancestor = fs::canonicalize(&cursor).map_err(|err| {
        AppError::io_error(format!(
            "Failed canonicalizing target parent directory '{}': {err}",
            cursor.display()
        ))
    })?;

    // 在任何建目录操作前，对最近存在规范祖先及其全部父级执行完整裸仓库与 `.git` 管理区边界检查
    ensure_no_bare_repo_or_git_metadata_in_ancestors(&canonical_existing_ancestor)?;

    let mut canonical_parent = canonical_existing_ancestor.clone();
    let parent_exists = uncreated_suffix.is_empty();
    for seg in uncreated_suffix.into_iter().rev() {
        canonical_parent.push(seg);
    }

    // 复核完整父路径不含 `.git` 路径段
    for comp in canonical_parent.components() {
        if let Component::Normal(seg) = comp {
            if seg.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                return Err(AppError::invalid_input(
                    "Target parent directory resolves inside a .git metadata directory",
                ));
            }
        }
    }

    let target_path = canonical_parent.join(&leaf_os);
    // 对规范化后的目标路径再次复核存在性与符号链接，防止经由父目录别名指向已有非空目录或符号链接
    inspect_target_path_entry(&target_path, allow_existing_empty_dir)?;

    let leaf_name = leaf_os.to_string_lossy().into_owned();
    let case_sensitive = platform::is_dir_case_sensitive(&canonical_existing_ancestor);
    let mutex_key = build_target_mutex_key(&canonical_parent, &leaf_name, case_sensitive);

    Ok(ResolvedRepoTarget {
        target_path,
        canonical_parent,
        canonical_existing_ancestor,
        parent_exists,
        leaf_name,
        mutex_key,
    })
}

pub(super) fn inspect_target_path_entry(
    target_path: &Path,
    allow_existing_empty_dir: bool,
) -> Result<(), AppError> {
    match fs::symlink_metadata(target_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(AppError::invalid_input(format!(
                    "Refusing to operate on symbolic link target path '{}'",
                    target_path.display()
                )));
            }
            if !allow_existing_empty_dir {
                return Err(AppError::invalid_input(format!(
                    "Target path '{}' already exists; refusing to overwrite or delete existing directory",
                    target_path.display()
                )));
            }
            if !meta.is_dir() {
                return Err(AppError::invalid_input(format!(
                    "Target path '{}' already exists and is not a directory",
                    target_path.display()
                )));
            }
            if fs::symlink_metadata(target_path.join(".git")).is_ok()
                || is_bare_git_repo_dir(target_path)
            {
                return Err(AppError::invalid_input(format!(
                    "Target path '{}' is already a Git repository",
                    target_path.display()
                )));
            }
            let mut entries = fs::read_dir(target_path).map_err(|err| {
                AppError::io_error(format!(
                    "Failed inspecting target directory '{}': {err}",
                    target_path.display()
                ))
            })?;
            if entries.next().is_some() {
                return Err(AppError::invalid_input(format!(
                    "Target directory '{}' is not empty",
                    target_path.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(AppError::io_error(format!(
            "Failed inspecting target path '{}': {err}",
            target_path.display()
        ))),
    }
}

/// 校验可选默认分支名（词法规则 + 原生 `git check-ref-format --branch`，透传受控隔离环境变量）
pub(super) async fn validate_default_branch_name(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    branch_name: &str,
) -> Result<String, AppError> {
    if branch_name.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Default branch name must not be empty when specified",
        ));
    }
    if branch_name
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(AppError::invalid_input(
            "Default branch name must not contain whitespace or control characters",
        ));
    }
    validate_branch_name_lexical(branch_name)?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());
    let args = [
        OsString::from("check-ref-format"),
        OsString::from("--branch"),
        OsString::from(branch_name),
    ];
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("LC_ALL", "C").env("LANG", "C");
    let out = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if !out.success {
        let detail = out.sanitized_stderr();
        let msg = if detail.trim().is_empty() {
            format!("Invalid default branch name '{branch_name}'")
        } else {
            format!(
                "Invalid default branch name '{branch_name}': {}",
                detail.trim()
            )
        };
        return Err(AppError::invalid_input(msg));
    }
    Ok(branch_name.to_string())
}
