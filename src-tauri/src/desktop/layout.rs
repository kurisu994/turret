use super::*;

/// 布局持久化文件名称、结构版本与 Working Copy 上下分割比例安全范围（与前端共享契约一致）
pub(crate) const LAYOUT_STORE_FILE_NAME: &str = "layout-store.json";
pub(crate) const LAYOUT_STORE_SCHEMA_VERSION: u32 = 1;
pub(crate) const MIN_WORKING_COPY_COMPOSER_RATIO: f64 = 0.15;
pub(crate) const MAX_WORKING_COPY_COMPOSER_RATIO: f64 = 0.75;

pub(crate) static NEXT_LAYOUT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn default_layout_store_schema_version() -> u32 {
    LAYOUT_STORE_SCHEMA_VERSION
}

/// 布局持久化文件根结构（条目按 `serde_json::Value` 存储，单仓损坏绝不连带破坏其余合法仓）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LayoutStoreFile {
    #[serde(default = "default_layout_store_schema_version")]
    pub(super) version: u32,
    #[serde(default)]
    pub(super) entries: HashMap<String, serde_json::Value>,
    /// 按存储键记录已落盘的最高单调写入序号（用于拦截乱序晚到的旧保存请求）
    #[serde(default)]
    pub(super) write_sequences: HashMap<String, u64>,
    /// 按存储键记录已落盘的最高单调写入代次（用于跨窗口乐观并发接管）
    #[serde(default)]
    pub(super) write_epochs: HashMap<String, u64>,
    /// 按存储键记录当前持有落盘权的窗口写入方标识
    #[serde(default)]
    pub(super) writer_ids: HashMap<String, String>,
}

pub(crate) fn shared_layout_store_lock() -> &'static StdMutex<()> {
    static LOCK: OnceLock<StdMutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| StdMutex::new(()))
}

pub(crate) fn normalize_path_lexical_and_canonical(
    path: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    if path.as_os_str().is_empty() {
        return Err(ipc::AppError::invalid_input("应用数据目录路径不能为空"));
    }
    if !path.is_absolute() {
        return Err(ipc::AppError::invalid_input(format!(
            "应用数据目录必须为绝对路径: '{}'",
            path.display()
        )));
    }
    for comp in path.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(ipc::AppError::invalid_input(format!(
                "应用数据目录不允许包含上级目录穿越段 '..': '{}'",
                path.display()
            )));
        }
    }

    // 沿最近已存在的祖先目录执行规范化并拼接未创建后缀，防止符号链接绕过 Git 仓库边界检查
    let mut existing = path.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return Err(ipc::AppError::io_error(format!(
                "应用数据目录根路径不可访问: '{}'",
                path.display()
            )));
        };
        suffix.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            return Err(ipc::AppError::io_error(format!(
                "应用数据目录缺少可规范化的祖先目录: '{}'",
                path.display()
            )));
        };
        existing = parent.to_path_buf();
    }

    let mut canonical = std::fs::canonicalize(&existing).map_err(|err| {
        ipc::AppError::io_error(format!(
            "规范化应用数据目录 '{}' 失败: {err}",
            existing.display()
        ))
    })?;
    for part in suffix.into_iter().rev() {
        canonical.push(part);
    }
    Ok(canonical)
}

pub(crate) fn is_bare_git_repo_dir(dir: &std::path::Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

pub(crate) fn path_is_within_or_equal(candidate: &std::path::Path, base: &std::path::Path) -> bool {
    candidate == base || candidate.starts_with(base)
}

/// 校验并规范化布局持久化使用的应用数据目录：
/// - 必须为不含 `..` 的绝对路径；
/// - 绝不能位于任何磁盘 Git 仓库工作区、`.git` 管理目录或裸仓库内部；
/// - 绝不能位于 `RepoManager` 中任何已知打开仓库的工作区、`git_dir` 或 `common_dir` 内。
pub fn validate_layout_app_data_dir(
    app_data_dir: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    let canonical = normalize_path_lexical_and_canonical(app_data_dir)?;

    for comp in canonical.components() {
        if let std::path::Component::Normal(seg) = comp {
            if seg.to_string_lossy().eq_ignore_ascii_case(".git") {
                return Err(ipc::AppError::invalid_input(format!(
                    "拒绝在 .git 管理目录内读写布局文件: '{}'",
                    canonical.display()
                )));
            }
        }
    }

    for ancestor in canonical.ancestors() {
        let dot_git = ancestor.join(".git");
        if std::fs::symlink_metadata(&dot_git).is_ok() || is_bare_git_repo_dir(ancestor) {
            return Err(ipc::AppError::invalid_input(format!(
                "拒绝在 Git 仓库工作区或元数据目录内读写布局文件: '{}'",
                canonical.display()
            )));
        }
    }

    let manager = crate::repo_manager::RepoManager::shared();
    for open_id in manager.list_open_repo_ids() {
        if let Ok(handle) = manager.get_handle(&open_id) {
            if path_is_within_or_equal(&canonical, handle.worktree_root())
                || path_is_within_or_equal(&canonical, handle.git_dir())
                || path_is_within_or_equal(&canonical, handle.common_dir())
            {
                return Err(ipc::AppError::invalid_input(format!(
                    "拒绝在已打开 Git 仓库 '{}' 目录内读写布局文件: '{}'",
                    open_id,
                    canonical.display()
                )));
            }
        }
    }

    Ok(canonical)
}

/// 基于显式隔离环境变量值与默认 Tauri 目录解析器解析应用数据目录（fail-closed，供无全局竞争单测验证）：
/// - `isolated_env = Some(_)`：严格校验并准备隔离根目录，返回 `<root>/app-data`；非法直接返回 `Err`，绝不调用 `resolve_default`；
/// - `isolated_env = None`：100% 沿用默认解析器并执行布局目录边界校验。
#[cfg(test)]
pub(crate) fn resolve_trusted_app_data_dir_with_fallback<F>(
    isolated_env: Option<&std::ffi::OsStr>,
    resolve_default: F,
) -> Result<PathBuf, ipc::AppError>
where
    F: FnOnce() -> Result<PathBuf, ipc::AppError>,
{
    if let Some(isolated) = prepare_isolated_runtime_from_value(isolated_env)? {
        return Ok(isolated.app_data_dir);
    }
    let resolved = resolve_default()?;
    validate_layout_app_data_dir(&resolved)
}

/// 直接从可信 Tauri `AppHandle` 解析并校验应用数据目录：
/// - 若进程处于隔离模式，直接复用启动阶段单次冻结的 `<root>/app-data`（未初始化则 fail-closed 报错，绝不重复解析或调用 `app.path().app_data_dir()`）；
/// - 未设置隔离环境变量时 100% 保持原逻辑（失败直接返回错误，绝不回退环境变量或临时目录）。
pub(crate) fn resolve_trusted_app_data_dir(
    app: &tauri::AppHandle,
) -> Result<PathBuf, ipc::AppError> {
    if let Some(isolated) = get_initialized_isolated_runtime()? {
        return Ok(isolated.app_data_dir.clone());
    }
    let resolved = app.path().app_data_dir().map_err(|err| {
        ipc::AppError::io_error(format!("无法从 Tauri 运行时解析可信应用数据目录: {err}"))
    })?;
    validate_layout_app_data_dir(&resolved)
}

pub(crate) fn normalize_layout_repo_id(repo_id: Option<&str>) -> Option<String> {
    repo_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(crate) fn layout_storage_key(window_kind: ipc::WindowKind, repo_id: Option<&str>) -> String {
    let kind_prefix = match window_kind {
        ipc::WindowKind::Main => "main",
        ipc::WindowKind::Bookmarks => "bookmarks",
    };
    match normalize_layout_repo_id(repo_id) {
        Some(id) => format!("{kind_prefix}::repo:{id}"),
        None => format!("{kind_prefix}::__global__"),
    }
}

pub(crate) fn default_layout_for(
    repo_id: Option<String>,
    window_kind: ipc::WindowKind,
) -> ipc::LayoutSnapshot {
    let mut fallback = ipc::LayoutSnapshot::default_main();
    fallback.repo_id = normalize_layout_repo_id(repo_id.as_deref());
    fallback.window_kind = window_kind;
    fallback
}

/// 严格校验待落盘的布局快照，阻断非有限/越界/非法比例与非法写入序号写入磁盘
pub fn validate_layout_snapshot_for_save(
    layout: &ipc::LayoutSnapshot,
) -> Result<(), ipc::AppError> {
    if layout.version == 0 {
        return Err(ipc::AppError::invalid_input(
            "Layout snapshot version must be greater than 0",
        ));
    }
    if layout.write_sequence == Some(0) {
        return Err(ipc::AppError::invalid_input(
            "Layout writeSequence must be greater than 0 when specified",
        ));
    }
    if layout.write_epoch == Some(0) {
        return Err(ipc::AppError::invalid_input(
            "Layout writeEpoch must be greater than 0 when specified",
        ));
    }
    if let Some(ref writer_id) = layout.writer_id {
        if writer_id.trim().is_empty() || writer_id.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "Layout writerId must be non-empty and contain no control characters when specified",
            ));
        }
    }
    if layout.expected_base_sequence == Some(0) {
        return Err(ipc::AppError::invalid_input(
            "Layout expectedBaseSequence must be greater than 0 when specified",
        ));
    }
    if layout.expected_base_epoch == Some(0) {
        return Err(ipc::AppError::invalid_input(
            "Layout expectedBaseEpoch must be greater than 0 when specified",
        ));
    }
    if let Some(ref base_writer_id) = layout.expected_base_writer_id {
        if base_writer_id.trim().is_empty() || base_writer_id.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "Layout expectedBaseWriterId must be non-empty and contain no control characters when specified",
            ));
        }
    }
    if !layout.has_valid_column_ratios() {
        return Err(ipc::AppError::invalid_input(
            "Layout column ratios must be finite positive numbers summing to 1.0",
        ));
    }
    if layout.width < ipc::MIN_WINDOW_WIDTH {
        return Err(ipc::AppError::invalid_input(format!(
            "Layout window width ({}) must be >= {}",
            layout.width,
            ipc::MIN_WINDOW_WIDTH
        )));
    }
    if layout.height == 0 {
        return Err(ipc::AppError::invalid_input(
            "Layout window height must be greater than 0",
        ));
    }
    if !layout.working_copy_composer_ratio.is_finite()
        || layout.working_copy_composer_ratio < MIN_WORKING_COPY_COMPOSER_RATIO
        || layout.working_copy_composer_ratio > MAX_WORKING_COPY_COMPOSER_RATIO
    {
        return Err(ipc::AppError::invalid_input(format!(
            "Layout workingCopyComposerRatio ({}) must be finite and within [{MIN_WORKING_COPY_COMPOSER_RATIO}, {MAX_WORKING_COPY_COMPOSER_RATIO}]",
            layout.working_copy_composer_ratio
        )));
    }
    if layout.sidebar_width < ipc::MIN_SIDEBAR_WIDTH {
        return Err(ipc::AppError::invalid_input(format!(
            "Layout sidebarWidth ({}) must be >= {}",
            layout.sidebar_width,
            ipc::MIN_SIDEBAR_WIDTH
        )));
    }
    if layout.right_panel_width < ipc::MIN_RIGHT_PANEL_WIDTH {
        return Err(ipc::AppError::invalid_input(format!(
            "Layout rightPanelWidth ({}) must be >= {}",
            layout.right_panel_width,
            ipc::MIN_RIGHT_PANEL_WIDTH
        )));
    }
    Ok(())
}

/// 校验布局快照自带的归属字段（`repo_id` 与 `window_kind`）与目标存储键是否严格一致
pub fn validate_layout_ownership(
    layout: &ipc::LayoutSnapshot,
    expected_repo_id: Option<&str>,
    expected_window_kind: ipc::WindowKind,
) -> Result<(), ipc::AppError> {
    let expected_repo = normalize_layout_repo_id(expected_repo_id);
    let actual_repo = normalize_layout_repo_id(layout.repo_id.as_deref());
    if actual_repo != expected_repo || layout.window_kind != expected_window_kind {
        return Err(ipc::AppError::invalid_input(format!(
            "布局快照归属不匹配：期望 (repoId={expected_repo:?}, windowKind={expected_window_kind:?})，实际 (repoId={actual_repo:?}, windowKind={:?})",
            layout.window_kind
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "layout_ownership_mismatch",
            "expectedRepoId": expected_repo,
            "actualRepoId": actual_repo,
            "expectedWindowKind": expected_window_kind,
            "actualWindowKind": layout.window_kind,
        })));
    }
    Ok(())
}

/// 对读取出的布局快照执行归属校验与边界安全清洗：
/// - 必须先验证快照内 `repo_id` 与 `window_kind` 与目标键一致，不匹配时直接拒绝采用并回退默认布局，绝不静默改写归属；
/// - 发现越界或非有限值时仅回退当前条目为默认布局。
pub fn sanitize_loaded_layout(
    layout: ipc::LayoutSnapshot,
    repo_id: Option<String>,
    window_kind: ipc::WindowKind,
) -> ipc::LayoutSnapshot {
    let normalized_repo_id = normalize_layout_repo_id(repo_id.as_deref());
    if validate_layout_ownership(&layout, normalized_repo_id.as_deref(), window_kind).is_err() {
        return default_layout_for(normalized_repo_id, window_kind);
    }
    if validate_layout_snapshot_for_save(&layout).is_ok() {
        let mut sanitized = layout;
        sanitized.repo_id = normalized_repo_id;
        sanitized.window_kind = window_kind;
        sanitized
    } else {
        default_layout_for(normalized_repo_id, window_kind)
    }
}

pub(crate) enum ReadLayoutStoreOutcome {
    Loaded(LayoutStoreFile),
    NotFound,
    CorruptJson,
}

/// 读取布局存储文件（带可选 `AppState` 同实例访问审计，W3A-R3-P1-12）：
/// - D0 隔离模式下经固定目录句柄与非跟随单硬链接校验（P0-01 防逃逸）；
/// - 非隔离生产模式下 100% 沿用基线 `std::fs::read`（P2-01）；
///
/// 仅文件缺失视为空存储，其余 I/O 错误必须保留原文件并直接返回错误。
fn read_layout_store_file_inner(
    store_path: &std::path::Path,
    state_opt: Option<&AppState>,
) -> Result<ReadLayoutStoreOutcome, ipc::AppError> {
    #[cfg(test)]
    match state_opt {
        Some(state) => state.record_test_data_dir_access("layout_load", store_path, false),
        None => AppState::record_test_data_dir_access_global("layout_load", store_path, false),
    }
    #[cfg(not(test))]
    let _ = state_opt;

    let bytes = match expected_isolated_app_data_dir_identity_for_file(store_path)? {
        Some(expected_dir_identity) => {
            match crate::platform::read_pinned_regular_file_nofollow(
                store_path,
                expected_dir_identity,
            ) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Ok(ReadLayoutStoreOutcome::NotFound),
                Err(err) => {
                    return Err(ipc::AppError::io_error(format!(
                        "读取布局存储文件 '{}' 失败（已保留原文件）: {err}",
                        store_path.display()
                    )));
                }
            }
        }
        None => match std::fs::read(store_path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ReadLayoutStoreOutcome::NotFound);
            }
            Err(err) => {
                return Err(ipc::AppError::io_error(format!(
                    "读取布局存储文件 '{}' 失败（已保留原文件）: {err}",
                    store_path.display()
                )));
            }
        },
    };

    match serde_json::from_slice::<LayoutStoreFile>(&bytes) {
        Ok(store) => Ok(ReadLayoutStoreOutcome::Loaded(store)),
        Err(_) => Ok(ReadLayoutStoreOutcome::CorruptJson),
    }
}

/// 读取布局存储文件（纯目录入口，自动登记全局测试诱饵监测）
pub(crate) fn read_layout_store_file(
    store_path: &std::path::Path,
) -> Result<ReadLayoutStoreOutcome, ipc::AppError> {
    read_layout_store_file_inner(store_path, None)
}

/// 读取布局存储文件并同步登记到给定 `AppState` 同实例访问审计日志与全局测试诱饵监测（W3A-R3-P1-12）
pub(super) fn read_layout_store_file_with_state(
    store_path: &std::path::Path,
    state: &AppState,
) -> Result<ReadLayoutStoreOutcome, ipc::AppError> {
    read_layout_store_file_inner(store_path, Some(state))
}

/// 临时文件独占清理守卫：仅在本次调用成功 `create_new` 后才负责清理
pub(crate) struct OwnedTempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl OwnedTempFileGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedTempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn atomic_write_layout_store_inner(
    target_path: &std::path::Path,
    bytes: &[u8],
    state_opt: Option<&AppState>,
) -> Result<(), ipc::AppError> {
    #[cfg(test)]
    match state_opt {
        Some(state) => state.record_test_data_dir_access("layout_save", target_path, true),
        None => AppState::record_test_data_dir_access_global("layout_save", target_path, true),
    }
    #[cfg(not(test))]
    let _ = state_opt;

    let parent = target_path
        .parent()
        .ok_or_else(|| ipc::AppError::io_error("布局存储路径缺少父目录"))?;
    let pinned_dir = match expected_isolated_app_data_dir_identity_for_file(target_path)? {
        Some(expected_dir_identity) => Some(
            crate::platform::verify_pinned_regular_file_target_for_write(
                target_path,
                expected_dir_identity,
            )
            .map_err(|err| {
                ipc::AppError::io_error(format!(
                    "校验布局应用数据目录 '{}' 失败: {err}",
                    parent.display()
                ))
            })?,
        ),
        None => {
            // 非隔离生产模式：100% 沿用基线建目录与原子替换路径（P2-01）
            std::fs::create_dir_all(parent).map_err(|err| {
                ipc::AppError::io_error(format!(
                    "创建布局应用数据目录 '{}' 失败: {err}",
                    parent.display()
                ))
            })?;
            None
        }
    };

    let seq = NEXT_LAYOUT_TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    let tmp_path = parent.join(format!(".layout-store.{pid}.{seq}.{nonce}.tmp"));

    // create_new 失败时绝不删除同名目标路径，仅在创建成功后激活临时文件清理守卫
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| {
            ipc::AppError::io_error(format!(
                "创建布局临时文件 '{}' 失败: {err}",
                tmp_path.display()
            ))
        })?;
    let mut tmp_guard = OwnedTempFileGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    file.write_all(bytes).map_err(|err| {
        ipc::AppError::io_error(format!(
            "写入布局临时文件 '{}' 失败: {err}",
            tmp_path.display()
        ))
    })?;
    file.flush().map_err(|err| {
        ipc::AppError::io_error(format!(
            "刷新布局临时文件 '{}' 失败: {err}",
            tmp_path.display()
        ))
    })?;
    file.sync_all().map_err(|err| {
        ipc::AppError::io_error(format!(
            "同步布局临时文件 '{}' 至磁盘失败: {err}",
            tmp_path.display()
        ))
    })?;
    drop(file);

    // 严禁先删除旧目标文件；隔离模式下复核钉住目录身份后原子替换，非隔离模式直接调用平台原生原子替换
    match pinned_dir {
        Some(ref pinned) => {
            crate::platform::atomic_replace_pinned_regular_file(pinned, &tmp_path, target_path)
        }
        None => crate::platform::atomic_replace_file(&tmp_path, target_path),
    }
    .map_err(|err| {
        ipc::AppError::io_error(format!(
            "原子替换布局存储文件 '{}' 失败（原文件已保留）: {err}",
            target_path.display()
        ))
    })?;
    tmp_guard.disarm();
    Ok(())
}

pub(crate) fn atomic_write_layout_store(
    target_path: &std::path::Path,
    bytes: &[u8],
) -> Result<(), ipc::AppError> {
    atomic_write_layout_store_inner(target_path, bytes, None)
}

pub(super) fn atomic_write_layout_store_with_state(
    target_path: &std::path::Path,
    bytes: &[u8],
    state: &AppState,
) -> Result<(), ipc::AppError> {
    atomic_write_layout_store_inner(target_path, bytes, Some(state))
}
