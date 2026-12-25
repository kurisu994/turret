//! D0 隔离目录与文件边界校验辅助模块（零真实用户目录访问、严禁吞没重解析点错误）

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use super::layout::{is_bare_git_repo_dir, path_is_within_or_equal};
use super::*;

/// Turret 正式桌面应用标识（与 `tauri.conf.json` 中 `identifier` 保持一致）
pub(crate) const OFFICIAL_APP_IDENTIFIER: &str = "dev.turret.app";

/// 词法规范化路径表示：消除冗余 `.` 与末尾路径分隔符（保留根目录 `/` 或 Windows 盘符根），
/// 防止 POSIX/macOS 上末尾 `/` 导致 `lstat` 意外跟随符号链接最终节点。
pub(crate) fn normalize_lexical_path_for_nofollow(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        out
    }
}

/// 生成用于互不重叠比较的纯词法规范变体（零磁盘 I/O，绝不触碰真实用户目录）：
/// - 统一消除尾部斜杠与 `.`；
/// - Windows 剥离 `\\?\` / `\\?\UNC\` 扩展前缀并按 ASCII 小写折叠；
/// - macOS 补充 `/tmp` <-> `/private/tmp`、`/var` <-> `/private/var`、`/etc` <-> `/private/etc` 系统前缀别名。
fn normalized_compare_variants(path: &Path) -> Vec<PathBuf> {
    let lexical = normalize_lexical_path_for_nofollow(path);
    let target = crate::platform::current_platform();
    if target == crate::platform::PlatformTarget::Windows {
        let raw = lexical.to_string_lossy();
        let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            raw.into_owned()
        };
        let norm = stripped
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        return vec![PathBuf::from(if norm.is_empty() { "/" } else { &norm })];
    }

    let mut variants = vec![lexical.clone()];
    if target == crate::platform::PlatformTarget::MacOs {
        let raw = lexical.to_string_lossy();
        for (alias, real) in [
            ("/tmp", "/private/tmp"),
            ("/var", "/private/var"),
            ("/etc", "/private/etc"),
        ] {
            if raw == alias {
                variants.push(PathBuf::from(real));
            } else if let Some(rest) = raw.strip_prefix(&format!("{alias}/")) {
                variants.push(PathBuf::from(format!("{real}/{rest}")));
            } else if raw == real {
                variants.push(PathBuf::from(alias));
            } else if let Some(rest) = raw.strip_prefix(&format!("{real}/")) {
                variants.push(PathBuf::from(format!("{alias}/{rest}")));
            }
        }
    }
    variants
}

/// 判断两条路径在跨平台词法规范形态下是否互有重叠（相等、互为祖先或子孙路径），全程零磁盘访问
pub(crate) fn paths_overlap(a: &Path, b: &Path) -> bool {
    let va = normalized_compare_variants(a);
    let vb = normalized_compare_variants(b);
    for pa in &va {
        for pb in &vb {
            if path_is_within_or_equal(pa, pb) || path_is_within_or_equal(pb, pa) {
                return true;
            }
        }
    }
    false
}

/// 基于当前平台标准环境变量与正式应用标识纯词法推导 Turret 正式应用数据与存储目录清单：
/// 全程仅读取环境变量，严禁对任何真实用户目录执行 `stat`、`ls` 或创建操作。
pub(crate) fn derive_official_app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    match crate::platform::current_platform() {
        crate::platform::PlatformTarget::MacOs => {
            if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
                let lib = PathBuf::from(home).join("Library");
                for sub in [
                    "Application Support",
                    "Caches",
                    "Logs",
                    "WebKit",
                    "Preferences",
                    "HTTPStorages",
                ] {
                    dirs.push(lib.join(sub).join(OFFICIAL_APP_IDENTIFIER));
                }
            }
        }
        crate::platform::PlatformTarget::Windows => {
            for var in ["APPDATA", "LOCALAPPDATA"] {
                if let Some(base) = std::env::var_os(var).filter(|v| !v.is_empty()) {
                    dirs.push(PathBuf::from(base).join(OFFICIAL_APP_IDENTIFIER));
                }
            }
            if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
                let app_data = PathBuf::from(profile).join("AppData");
                dirs.push(app_data.join("Roaming").join(OFFICIAL_APP_IDENTIFIER));
                dirs.push(app_data.join("Local").join(OFFICIAL_APP_IDENTIFIER));
            }
        }
        crate::platform::PlatformTarget::Linux => {
            let home_opt = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            if let Some(xdg_data) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
                dirs.push(PathBuf::from(xdg_data).join(OFFICIAL_APP_IDENTIFIER));
            } else if let Some(ref home) = home_opt {
                dirs.push(
                    home.join(".local")
                        .join("share")
                        .join(OFFICIAL_APP_IDENTIFIER),
                );
            }
            if let Some(xdg_cfg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                dirs.push(PathBuf::from(xdg_cfg).join(OFFICIAL_APP_IDENTIFIER));
            } else if let Some(ref home) = home_opt {
                dirs.push(home.join(".config").join(OFFICIAL_APP_IDENTIFIER));
            }
            if let Some(xdg_cache) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
                dirs.push(PathBuf::from(xdg_cache).join(OFFICIAL_APP_IDENTIFIER));
            } else if let Some(ref home) = home_opt {
                dirs.push(home.join(".cache").join(OFFICIAL_APP_IDENTIFIER));
            }
        }
    }
    // 同时排斥 `default_bookmark_data_dir` 的默认临时目录回退路径 `<temp_dir>/dev.turret.app`
    dirs.push(std::env::temp_dir().join(OFFICIAL_APP_IDENTIFIER));
    dirs
}

/// 校验候选隔离路径与给定受保护正式目录清单互不重叠（既不允许落入正式目录内，也不允许作为正式目录的祖先目录）
pub(crate) fn reject_overlapping_official_app_dirs_with(
    candidate: &Path,
    forbidden_dirs: &[PathBuf],
    label: &str,
) -> Result<(), ipc::AppError> {
    for forbidden in forbidden_dirs {
        if paths_overlap(candidate, forbidden) {
            return Err(ipc::AppError::invalid_input(format!(
                "拒绝将正式应用数据/存储目录或其重叠路径用作隔离{label}: '{}'",
                candidate.display()
            )));
        }
    }
    Ok(())
}

/// 校验候选隔离路径不与当前宿主 Turret 正式应用数据/缓存/日志/WebView 目录重叠（零真实用户目录触碰）
pub(crate) fn reject_overlapping_official_app_dirs(
    candidate: &Path,
    label: &str,
) -> Result<(), ipc::AppError> {
    let official_dirs = derive_official_app_dirs();
    reject_overlapping_official_app_dirs_with(candidate, &official_dirs, label)
}

/// 校验路径自身（经词法去尾斜杠后，若存在）不为符号链接或重解析点，且期望目录/常规文件类型严格匹配；
/// 所有重解析点探测 I/O 错误必须向上传播，严禁 `unwrap_or(false)` 吞错。
pub(crate) fn reject_symlink_or_wrong_type(
    path: &Path,
    expect_dir: bool,
    label: &str,
) -> Result<bool, ipc::AppError> {
    let normalized = normalize_lexical_path_for_nofollow(path);
    let meta = match fs::symlink_metadata(&normalized) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离{label} '{}' 元数据失败: {err}",
                normalized.display()
            )));
        }
    };

    let is_reparse = crate::platform::is_symlink_or_reparse_point(&normalized).map_err(|err| {
        ipc::AppError::io_error(format!(
            "检测隔离{label} '{}' 重解析点状态失败: {err}",
            normalized.display()
        ))
    })?;

    if meta.file_type().is_symlink() || is_reparse {
        return Err(ipc::AppError::invalid_input(format!(
            "拒绝将符号链接或重解析点用作隔离{label}: '{}'",
            normalized.display()
        )));
    }

    if expect_dir && !meta.is_dir() {
        return Err(ipc::AppError::invalid_input(format!(
            "隔离{label}必须为常规目录而非文件或其他类型: '{}'",
            normalized.display()
        )));
    }
    if !expect_dir && !meta.is_file() {
        return Err(ipc::AppError::invalid_input(format!(
            "隔离{label}必须为常规文件而非目录或其他类型: '{}'",
            normalized.display()
        )));
    }

    Ok(true)
}

/// 沿待创建路径向上检查最近已存在祖先，拦截悬空符号链接/重解析点或非目录阻塞项（错误严格向上传播）
pub(crate) fn validate_uncreated_ancestor_chain(path: &Path) -> Result<(), ipc::AppError> {
    let mut cursor = normalize_lexical_path_for_nofollow(path);
    loop {
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                let is_reparse =
                    crate::platform::is_symlink_or_reparse_point(&cursor).map_err(|err| {
                        ipc::AppError::io_error(format!(
                            "检测隔离根目录祖先 '{}' 重解析点状态失败: {err}",
                            cursor.display()
                        ))
                    })?;
                if (meta.file_type().is_symlink() || is_reparse) && fs::metadata(&cursor).is_err() {
                    return Err(ipc::AppError::invalid_input(format!(
                        "隔离根目录路径包含无效或悬空符号链接/重解析点祖先: '{}'",
                        cursor.display()
                    )));
                }
                if !meta.file_type().is_symlink() && !is_reparse && !meta.is_dir() {
                    return Err(ipc::AppError::invalid_input(format!(
                        "隔离根目录祖先路径不是目录，无法创建: '{}'",
                        cursor.display()
                    )));
                }
                return Ok(());
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let Some(parent) = cursor.parent() else {
                    return Err(ipc::AppError::io_error(format!(
                        "隔离根目录缺少可访问祖先路径: '{}'",
                        path.display()
                    )));
                };
                cursor = parent.to_path_buf();
            }
            Err(err) => {
                return Err(ipc::AppError::io_error(format!(
                    "无法访问隔离根目录祖先 '{}': {err}",
                    cursor.display()
                )));
            }
        }
    }
}

/// 判断给定目录自身是否为 Git 仓库工作区、`.git` 目录、裸仓库或仓库管理目录（含 linked worktree gitdir）
pub(crate) fn is_git_repository_or_admin_dir(dir: &Path) -> bool {
    if fs::symlink_metadata(dir.join(".git")).is_ok() {
        return true;
    }
    if is_bare_git_repo_dir(dir) {
        return true;
    }
    // 覆盖 linked worktree gitdir（`HEAD` + `commondir`/`gitdir`）及不完整但已初始化的 Git 管理目录（`HEAD` + `objects`）
    if dir.join("HEAD").is_file()
        && (dir.join("commondir").is_file()
            || dir.join("gitdir").is_file()
            || dir.join("objects").is_dir())
    {
        return true;
    }
    false
}

/// 在任何文件写入或探针之前校验目录的 Git 边界与正式目录排斥（覆盖工作区、`.git`、裸仓库、仓库管理目录与已打开仓库）
pub(crate) fn validate_isolated_dir_git_boundary(
    path: &Path,
    label: &str,
) -> Result<PathBuf, ipc::AppError> {
    let normalized = normalize_lexical_path_for_nofollow(path);
    reject_overlapping_official_app_dirs(&normalized, label)?;

    let canonical = validate_layout_app_data_dir(&normalized)?;
    reject_overlapping_official_app_dirs(&canonical, label)?;

    for ancestor in canonical.ancestors() {
        if is_git_repository_or_admin_dir(ancestor) {
            return Err(ipc::AppError::invalid_input(format!(
                "拒绝在 Git 仓库、裸仓库或仓库管理目录内使用隔离{label}: '{}'",
                canonical.display()
            )));
        }
    }

    // 二次覆盖与已打开仓库互不重叠（含目标为已打开仓库父目录或子目录）
    let manager = crate::repo_manager::RepoManager::shared();
    for open_id in manager.list_open_repo_ids() {
        if let Ok(handle) = manager.get_handle(&open_id) {
            if paths_overlap(&canonical, handle.worktree_root())
                || paths_overlap(&canonical, handle.git_dir())
                || paths_overlap(&canonical, handle.common_dir())
            {
                return Err(ipc::AppError::invalid_input(format!(
                    "拒绝将已打开 Git 仓库 '{}' 重叠路径用作隔离{label}: '{}'",
                    open_id,
                    canonical.display()
                )));
            }
        }
    }

    Ok(canonical)
}

/// 在任何写入或探针之前确保隔离子目录满足非符号链接、非 Git 仓库/管理目录、不重叠正式目录且为常规目录
pub(crate) fn ensure_isolated_subdir(path: &Path, label: &str) -> Result<PathBuf, ipc::AppError> {
    let normalized = normalize_lexical_path_for_nofollow(path);
    reject_symlink_or_wrong_type(&normalized, true, label)?;
    let _pre_boundary = validate_isolated_dir_git_boundary(&normalized, label)?;

    fs::create_dir_all(&normalized).map_err(|err| {
        ipc::AppError::io_error(format!(
            "创建隔离{label} '{}' 失败: {err}",
            normalized.display()
        ))
    })?;
    let exists = reject_symlink_or_wrong_type(&normalized, true, label)?;
    if !exists {
        return Err(ipc::AppError::io_error(format!(
            "创建隔离{label} '{}' 后验证失败",
            normalized.display()
        )));
    }
    let canonical = fs::canonicalize(&normalized).map_err(|err| {
        ipc::AppError::io_error(format!(
            "规范化隔离{label} '{}' 失败: {err}",
            normalized.display()
        ))
    })?;
    reject_symlink_or_wrong_type(&canonical, true, label)?;
    validate_isolated_dir_git_boundary(&canonical, label)
}

/// 核验已存在的空配置文件确为非符号链接、单硬链接常规文件且长度为 0 字节（非空直接拒绝启动且保留原文件）
fn verify_pinned_empty_regular_file(
    pinned_parent: &crate::platform::PinnedDirectoryHandle,
    path: &Path,
    label: &str,
) -> Result<(), ipc::AppError> {
    let file_name = path.file_name().ok_or_else(|| {
        ipc::AppError::invalid_input(format!("隔离{label}路径缺少文件名: '{}'", path.display()))
    })?;
    let opened = pinned_parent
        .open_child_regular_file_nofollow_os(file_name, false)
        .map_err(|err| {
            ipc::AppError::invalid_input(format!(
                "隔离{label} '{}' 非常规文件或存在符号链接/重解析点风险: {err}",
                path.display()
            ))
        })?;
    let Some((info, file)) = opened else {
        return Err(ipc::AppError::io_error(format!(
            "隔离{label} '{}' 验证时不存在",
            path.display()
        )));
    };
    if info.nlink != 1 {
        return Err(ipc::AppError::invalid_input(format!(
            "拒绝将多硬链接文件用作隔离{label} '{}' (nlink={})",
            path.display(),
            info.nlink
        )));
    }
    let meta = file.metadata().map_err(|err| {
        ipc::AppError::io_error(format!(
            "读取隔离{label} '{}' 元数据失败: {err}",
            path.display()
        ))
    })?;
    if meta.len() != 0 {
        return Err(ipc::AppError::invalid_input(format!(
            "拒绝启动：已有隔离{label} '{}' 非空（{} 字节），已保留原文件且禁止静默截断",
            path.display(),
            meta.len()
        )));
    }
    Ok(())
}

/// 确保隔离目录下的空 Git 配置文件存在、非符号链接、单硬链接常规文件且严格为空（0 字节）；
/// 若文件已存在（含并发 `AlreadyExists` 分支）且非空，直接 fail-closed 拒绝启动并原样保留原文件，严禁静默截断。
pub(crate) fn ensure_isolated_empty_file(
    pinned_parent: &crate::platform::PinnedDirectoryHandle,
    path: &Path,
    label: &str,
) -> Result<(), ipc::AppError> {
    let existed = reject_symlink_or_wrong_type(path, false, label)?;
    if !existed {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                reject_symlink_or_wrong_type(path, false, label)?;
            }
            Err(err) => {
                return Err(ipc::AppError::io_error(format!(
                    "创建隔离{label} '{}' 失败: {err}",
                    path.display()
                )));
            }
        }
    }
    let verified = reject_symlink_or_wrong_type(path, false, label)?;
    if !verified {
        return Err(ipc::AppError::io_error(format!(
            "创建隔离{label} '{}' 后验证失败",
            path.display()
        )));
    }
    verify_pinned_empty_regular_file(pinned_parent, path, label)
}

/// 启动期复用已有隔离根时，提前对 `<root>/app-data` 内既有三份持久化文件执行非跟随单硬链接校验（P0-01）
pub(crate) fn validate_existing_isolated_app_data_files(
    pinned_app_data: &crate::platform::PinnedDirectoryHandle,
    app_data_dir: &Path,
) -> Result<(), ipc::AppError> {
    for file_name in [
        "bookmarks.json",
        LAYOUT_STORE_FILE_NAME,
        crate::ai::keychain::KEYCHAIN_METADATA_FILE_NAME,
    ] {
        match pinned_app_data.inspect_child_entry_nofollow(file_name) {
            Ok(None) => {}
            Ok(Some(crate::platform::PinnedChildEntryInfo::RegularFile(info)))
                if info.nlink == 1 => {}
            Ok(Some(crate::platform::PinnedChildEntryInfo::RegularFile(info))) => {
                return Err(ipc::AppError::invalid_input(format!(
                    "拒绝复用隔离应用数据目录：'{}' 为多硬链接文件 (nlink={})",
                    app_data_dir.join(file_name).display(),
                    info.nlink
                )));
            }
            Ok(Some(crate::platform::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                return Err(ipc::AppError::invalid_input(format!(
                    "拒绝复用隔离应用数据目录：'{}' 为符号链接或重解析点",
                    app_data_dir.join(file_name).display()
                )));
            }
            Ok(Some(crate::platform::PinnedChildEntryInfo::OtherFileType)) => {
                return Err(ipc::AppError::invalid_input(format!(
                    "拒绝复用隔离应用数据目录：'{}' 不是常规文件",
                    app_data_dir.join(file_name).display()
                )));
            }
            Err(err) => {
                return Err(ipc::AppError::io_error(format!(
                    "检查隔离应用数据文件 '{}' 失败: {err}",
                    app_data_dir.join(file_name).display()
                )));
            }
        }
    }
    Ok(())
}

/// 验证指定隔离目录真实可写（创建独占探针文件并立即删除，杜绝只读或权限受限目录静默放行）
pub(crate) fn verify_isolated_dir_writable(dir: &Path, label: &str) -> Result<(), ipc::AppError> {
    let probe_path = dir.join(format!(
        ".turret-iso-probe-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .map_err(|err| {
            ipc::AppError::io_error(format!("隔离{label} '{}' 不可写入: {err}", dir.display()))
        })?;
    drop(file);
    let _ = fs::remove_file(&probe_path);
    Ok(())
}
