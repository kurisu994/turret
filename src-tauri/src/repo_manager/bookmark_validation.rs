use super::*;

/// 探测候选应用数据目录是否安全且真实可创建可写（P1-08）：
/// 必须先完成规范化与 Git 工作树 / `.git` / 裸仓库边界校验，校验通过后才允许 `create_dir_all` 或写入探针文件，
/// 彻底杜绝目录指向仓库时先落盘再报错。
pub(super) fn is_app_data_dir_writable(candidate: &Path) -> bool {
    let Ok(validated) = validate_bookmark_data_dir(candidate, &[]) else {
        return false;
    };
    if fs::create_dir_all(&validated).is_err() {
        return false;
    }
    let probe_path = validated.join(format!(
        ".turret-dir-probe-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe_path);
            true
        }
        Err(_) => false,
    }
}

/// 解析应用默认书签数据目录（零平台条件编译，统一经 `crate::platform::current_platform()` 分派；
/// 若标准应用数据目录受限不可写则平滑回退至系统临时目录下的应用数据子目录）
pub(super) fn default_bookmark_data_dir() -> PathBuf {
    let primary = match platform::current_platform() {
        PlatformTarget::MacOs => std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("dev.turret.app")
            }),
        PlatformTarget::Windows => std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()))
            .map(|base| PathBuf::from(base).join("dev.turret.app"))
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|v| !v.is_empty())
                    .map(|home| {
                        PathBuf::from(home)
                            .join("AppData")
                            .join("Roaming")
                            .join("dev.turret.app")
                    })
            }),
        PlatformTarget::Linux => std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(|base| PathBuf::from(base).join("dev.turret.app"))
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|home| {
                        PathBuf::from(home)
                            .join(".local")
                            .join("share")
                            .join("dev.turret.app")
                    })
            }),
    };

    if let Some(dir) = primary.filter(|dir| is_app_data_dir_writable(dir)) {
        return dir;
    }
    std::env::temp_dir().join("dev.turret.app")
}

/// 将规范路径格式化为跨平台一致的字符串（剥离 Windows 扩展前缀并复用 `crate::platform::normalize_os_path`）
pub(super) fn canonical_path_to_string(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc_rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    platform::normalize_os_path(&stripped, platform::current_platform()).git_path
}

/// 生成跨平台路径去重键（P1-10：绝不静默裁剪路径前后空格；Windows 按 ASCII 大小写折叠，POSIX 严格区分大小写）
pub(super) fn canonical_dedup_key(canonical_path: &str) -> String {
    if canonical_path.trim().is_empty() {
        return String::new();
    }
    let normalized =
        platform::normalize_os_path(canonical_path, platform::current_platform()).git_path;
    if platform::current_platform() == PlatformTarget::Windows {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// 从工作区根目录提取人类可读的默认仓库展示名称
pub(super) fn default_repo_display_name(worktree_root: &Path) -> String {
    worktree_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| canonical_path_to_string(worktree_root))
}

/// 获取当前 Unix 毫秒时间戳（钳制在 JS 安全整数上界内）
pub(super) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        .unwrap_or(0)
        .min(MAX_JS_SAFE_INT)
}

/// 校验必填非空且不含控制字符的普通文本字段（如名称、ID，允许裁剪首尾空白）
pub(super) fn validate_non_empty_field(raw: &str, field_name: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain control characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// 校验必填非空且不含控制字符的文件系统路径字段（P1-10：非空判定使用 `trim()`，返回值完整保留原始路径前后空格）
pub(super) fn validate_non_empty_path_field(
    raw: &str,
    field_name: &str,
) -> Result<String, AppError> {
    if raw.trim().is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain control characters"
        )));
    }
    Ok(raw.to_string())
}

/// 校验可选文件夹 ID（非空、无控制字符且存在于当前文件夹列表中）
pub(super) fn validate_optional_folder_id(
    raw: Option<String>,
    folders: &[BookmarkFolder],
) -> Result<Option<String>, AppError> {
    let Some(raw_id) = raw else {
        return Ok(None);
    };
    let id = validate_non_empty_field(&raw_id, "folderId")?;
    if !folders.iter().any(|folder| folder.id == id) {
        return Err(AppError::invalid_input(format!(
            "Bookmark folder not found: {id}"
        )));
    }
    Ok(Some(id))
}

/// 检测将 `folder_id` 的父目录设置为 `candidate_parent_id` 是否会形成自环或祖先环路
pub(super) fn would_create_folder_cycle(
    folders: &[BookmarkFolder],
    folder_id: &str,
    candidate_parent_id: Option<&str>,
) -> bool {
    let Some(start_parent) = candidate_parent_id else {
        return false;
    };
    if start_parent == folder_id {
        return true;
    }
    let parent_map: HashMap<&str, Option<&str>> = folders
        .iter()
        .map(|folder| (folder.id.as_str(), folder.parent_id.as_deref()))
        .collect();
    let mut visited = HashSet::with_capacity(folders.len().saturating_add(1));
    visited.insert(folder_id);
    let mut cursor = Some(start_parent);
    while let Some(curr) = cursor {
        if !visited.insert(curr) {
            return true;
        }
        cursor = parent_map.get(curr).copied().flatten();
    }
    false
}

/// 紧凑重编文件夹与书签的 `sort_order`（从 0 起连续递增）
pub(super) fn normalize_sort_orders(store: &mut BookmarkStoreSnapshot) {
    for (idx, folder) in store.folders.iter_mut().enumerate() {
        folder.sort_order = u32::try_from(idx).unwrap_or(u32::MAX);
    }
    for (idx, bookmark) in store.bookmarks.iter_mut().enumerate() {
        bookmark.sort_order = u32::try_from(idx).unwrap_or(u32::MAX);
    }
}

/// 按请求顺序稳定重排切片元素（拒绝空 ID、重复 ID 或未知 ID；未列出的剩余项保持原相对顺序附于末尾）
pub(super) fn apply_reorder_ids<T, F>(
    items: &mut [T],
    ordered_ids: &[String],
    get_id: F,
    kind_label: &str,
) -> Result<(), AppError>
where
    F: Fn(&T) -> &str,
{
    let mut requested_pos: HashMap<String, usize> = HashMap::with_capacity(ordered_ids.len());
    for (idx, raw_id) in ordered_ids.iter().enumerate() {
        let id = validate_non_empty_field(raw_id, kind_label)?;
        if requested_pos.insert(id.clone(), idx).is_some() {
            return Err(AppError::invalid_input(format!(
                "Duplicate {kind_label} id in reorder request: {id}"
            )));
        }
    }
    for id in requested_pos.keys() {
        if !items.iter().any(|item| get_id(item) == id.as_str()) {
            return Err(AppError::invalid_input(format!(
                "Unknown {kind_label} id in reorder request: {id}"
            )));
        }
    }

    // 切片 `sort_by_key` 为稳定排序：未在请求中出现的项保持原相对顺序附于末尾
    items.sort_by_key(|item| {
        requested_pos
            .get(get_id(item))
            .copied()
            .unwrap_or(usize::MAX)
    });
    Ok(())
}

/// 清洗持久化书签存储快照（打断成环或悬空父文件夹、按规范路径去重书签与最近列表、清空落盘摘要；P0-05 严禁擅自改写已有 `schema_version`）
pub(super) fn sanitize_bookmark_store(store: &mut BookmarkStoreSnapshot) {
    store.folders.sort_by_key(|folder| folder.sort_order);
    let mut seen_folder_ids: HashSet<String> = HashSet::with_capacity(store.folders.len());
    store.folders.retain(|folder| {
        let trimmed = folder.id.trim();
        !trimmed.is_empty() && seen_folder_ids.insert(trimmed.to_string())
    });

    let valid_folder_ids: HashSet<String> = store
        .folders
        .iter()
        .map(|folder| folder.id.clone())
        .collect();
    for folder in &mut store.folders {
        if folder
            .parent_id
            .as_deref()
            .is_some_and(|pid| pid == folder.id || !valid_folder_ids.contains(pid))
        {
            folder.parent_id = None;
        }
    }

    for idx in 0..store.folders.len() {
        let folder_id = store.folders[idx].id.clone();
        let candidate_parent = store.folders[idx].parent_id.clone();
        if would_create_folder_cycle(&store.folders, &folder_id, candidate_parent.as_deref()) {
            store.folders[idx].parent_id = None;
        }
    }

    store.bookmarks.sort_by_key(|bm| bm.sort_order);
    let mut seen_bm_ids: HashSet<String> = HashSet::with_capacity(store.bookmarks.len());
    let mut seen_bm_keys: HashSet<String> = HashSet::with_capacity(store.bookmarks.len());
    store.bookmarks.retain(|bm| {
        let id_ok = !bm.id.trim().is_empty() && seen_bm_ids.insert(bm.id.clone());
        let key = canonical_dedup_key(&bm.canonical_git_dir_path);
        let key_ok = !key.is_empty() && seen_bm_keys.insert(key);
        id_ok && key_ok
    });
    for bm in &mut store.bookmarks {
        if bm
            .folder_id
            .as_deref()
            .is_some_and(|fid| !valid_folder_ids.contains(fid))
        {
            bm.folder_id = None;
        }
        bm.summary = None;
    }

    store
        .recents
        .sort_by_key(|entry| std::cmp::Reverse(entry.last_opened_at_ms));
    let mut seen_recent_keys: HashSet<String> = HashSet::with_capacity(store.recents.len());
    store.recents.retain(|entry| {
        let key = canonical_dedup_key(&entry.canonical_git_dir_path);
        !key.is_empty() && seen_recent_keys.insert(key)
    });
    if store.recents.len() > MAX_RECENT_REPOS {
        store.recents.truncate(MAX_RECENT_REPOS);
    }

    normalize_sort_orders(store);
}

pub(super) fn empty_bookmark_store() -> BookmarkStoreSnapshot {
    BookmarkStoreSnapshot {
        schema_version: BOOKMARK_STORE_SCHEMA_VERSION,
        folders: Vec::new(),
        bookmarks: Vec::new(),
        recents: Vec::new(),
    }
}

pub(super) fn is_bare_git_repo_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

pub(super) fn path_is_within_or_equal(candidate: &Path, base: &Path) -> bool {
    candidate == base || candidate.starts_with(base)
}

/// 校验书签持久化数据目录边界：绝不允许写入任何 Git 工作区、`.git` 管理目录或裸仓库内部（遵循 Q11 隔离约定）
pub(super) fn validate_bookmark_data_dir(
    raw_dir: &Path,
    open_handles: &[Arc<RepoHandle>],
) -> Result<PathBuf, AppError> {
    if raw_dir.as_os_str().is_empty() {
        return Err(AppError::invalid_input(
            "Bookmark data directory path must not be empty",
        ));
    }
    for comp in raw_dir.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(AppError::invalid_input(format!(
                "Bookmark data directory must not contain '..' traversal segments: '{}'",
                raw_dir.display()
            )));
        }
    }

    let abs_dir = if raw_dir.is_absolute() {
        raw_dir.to_path_buf()
    } else {
        let cwd = std::env::current_dir().map_err(|err| {
            AppError::io_error(format!(
                "Failed to resolve current working directory for bookmark data dir '{}': {err}",
                raw_dir.display()
            ))
        })?;
        cwd.join(raw_dir)
    };

    let mut existing = abs_dir.clone();
    let mut suffix: Vec<OsString> = Vec::new();
    while fs::symlink_metadata(&existing).is_err() {
        let Some(name) = existing.file_name() else {
            return Err(AppError::io_error(format!(
                "Bookmark data directory root is inaccessible: '{}'",
                abs_dir.display()
            )));
        };
        suffix.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            return Err(AppError::io_error(format!(
                "Bookmark data directory lacks canonicalizable ancestor: '{}'",
                abs_dir.display()
            )));
        };
        existing = parent.to_path_buf();
    }

    let mut canonical = fs::canonicalize(&existing).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize bookmark data directory '{}': {err}",
            existing.display()
        ))
    })?;
    for part in suffix.into_iter().rev() {
        canonical.push(part);
    }

    let has_dot_git_component = canonical.components().any(|comp| {
        matches!(
            comp,
            std::path::Component::Normal(seg) if seg.to_string_lossy().eq_ignore_ascii_case(".git")
        )
    });
    if has_dot_git_component {
        return Err(AppError::invalid_input(format!(
            "Refusing to read or write bookmarks inside .git directory: '{}'",
            canonical.display()
        )));
    }

    for ancestor in canonical.ancestors() {
        let dot_git = ancestor.join(".git");
        let has_git_marker = match fs::symlink_metadata(&dot_git) {
            Ok(meta) if meta.file_type().is_dir() => {
                dot_git.join("HEAD").is_file()
                    || (dot_git.join("objects").is_dir() && dot_git.join("refs").is_dir())
            }
            Ok(_) => true,
            Err(_) => false,
        };
        if has_git_marker || is_bare_git_repo_dir(ancestor) {
            return Err(AppError::invalid_input(format!(
                "Refusing to read or write bookmarks inside a Git repository: '{}'",
                canonical.display()
            )));
        }
    }

    for handle in open_handles {
        if path_is_within_or_equal(&canonical, handle.worktree_root())
            || path_is_within_or_equal(&canonical, handle.git_dir())
            || path_is_within_or_equal(&canonical, handle.common_dir())
        {
            return Err(AppError::invalid_input(format!(
                "Refusing to read or write bookmarks inside open repository '{}': '{}'",
                handle.repo_id(),
                canonical.display()
            )));
        }
    }

    Ok(canonical)
}
