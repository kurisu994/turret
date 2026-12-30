//! 显式隔离启动契约（`TURRET_ISOLATED_DATA_DIR`）的集中单次解析、fail-closed 校验与 Tauri/共享服务挂载

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

use super::isolation_fs::{
    ensure_isolated_empty_file, ensure_isolated_subdir, normalize_lexical_path_for_nofollow,
    reject_overlapping_official_app_dirs, reject_symlink_or_wrong_type,
    validate_existing_isolated_app_data_files, validate_isolated_dir_git_boundary,
    validate_uncreated_ancestor_chain, verify_isolated_dir_writable,
};
use super::*;

/// 显式启用桌面应用隔离模式的环境变量名（未设置时 100% 保持原生产行为）
pub const TURRET_ISOLATED_DATA_DIR_ENV: &str = "TURRET_ISOLATED_DATA_DIR";

/// 隔离启动模式下经严格校验并单次冻结的目录布局、目录身份与环境覆盖配置
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedRuntimeConfig {
    /// 规范化后的隔离根目录 `<root>`
    pub root_dir: PathBuf,
    /// 应用数据目录 `<root>/app-data`（书签、布局、AI 非敏感元数据与冒烟报告）
    pub app_data_dir: PathBuf,
    /// 启动初始化时钉住的 `<root>/app-data` 底层文件系统目录身份（用于运行期 P0-01 防逃逸复核）
    pub app_data_dir_identity: crate::platform::FileIdentity,
    /// 隔离 `HOME` / `USERPROFILE` 目录 `<root>/home`
    pub home_dir: PathBuf,
    /// 隔离 `XDG_CONFIG_HOME` 目录 `<root>/xdg`
    pub xdg_config_home: PathBuf,
    /// 隔离 `GNUPGHOME` 目录 `<root>/gnupg`
    pub gnupg_home: PathBuf,
    /// 隔离 `GIT_CONFIG_GLOBAL` 空配置文件 `<root>/git/gitconfig`
    pub git_config_global: PathBuf,
    /// 隔离 `GIT_CONFIG_SYSTEM` 空配置文件 `<root>/git/system-gitconfig`
    pub git_config_system: PathBuf,
    /// 隔离凭据文件存储目录 `<root>/keychain`
    pub keychain_dir: PathBuf,
    /// 隔离 WebView 本地数据目录 `<root>/webview`（覆盖 Windows WebView2 / Linux WebKitGTK 数据目录）
    pub webview_dir: PathBuf,
    /// 隔离缓存目录 `<root>/caches`（覆盖 Tauri `app_cache_dir`）
    pub cache_dir: PathBuf,
    /// 隔离日志目录 `<root>/logs`（覆盖 Tauri `app_log_dir`）
    pub log_dir: PathBuf,
    /// 隔离废纸篓目录 `<root>/trash`（D0 隔离模式文件 Discard 专用，启动期单次冻结，绝不触碰真实系统废纸篓，P0-07）
    pub trash_dir: PathBuf,
}

impl IsolatedRuntimeConfig {
    /// 生成注入到 `RepoManager` 与 `EnvFixState` 的全部 Git 隔离环境变量（6 项核心变量 + `USERPROFILE`）
    pub fn git_env_overrides(&self) -> Vec<(OsString, OsString)> {
        vec![
            (
                OsString::from("HOME"),
                self.home_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("USERPROFILE"),
                self.home_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                self.xdg_config_home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GNUPGHOME"),
                self.gnupg_home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                self.git_config_global.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                self.git_config_system.as_os_str().to_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        ]
    }
}

/// 进程级或独立槽位内单次初始化后的不可变隔离运行态
#[derive(Debug, Clone)]
enum IsolatedSlotState {
    Disabled,
    Enabled(Arc<IsolatedRuntimeConfig>),
    Failed(ipc::AppError),
}

/// 单次解析并冻结隔离配置的同步槽位（生产使用全局静态实例，单测可构造独立实例实现零全局竞争验证）
#[derive(Debug, Default)]
pub(crate) struct IsolatedRuntimeSlot {
    cell: OnceLock<IsolatedSlotState>,
}

impl IsolatedRuntimeSlot {
    pub(crate) const fn new() -> Self {
        Self {
            cell: OnceLock::new(),
        }
    }

    /// 仅在首次调用时解析并准备隔离运行时，后续调用一律直接返回同一份不可变冻结结果（不重复解析与写探针）
    pub(crate) fn init_once_with(
        &self,
        raw: Option<&OsStr>,
    ) -> Result<Option<Arc<IsolatedRuntimeConfig>>, ipc::AppError> {
        let state = self
            .cell
            .get_or_init(|| match prepare_isolated_runtime_from_value(raw) {
                Ok(None) => IsolatedSlotState::Disabled,
                Ok(Some(cfg)) => IsolatedSlotState::Enabled(Arc::new(cfg)),
                Err(err) => IsolatedSlotState::Failed(err),
            });
        match state {
            IsolatedSlotState::Disabled => Ok(None),
            IsolatedSlotState::Enabled(cfg) => Ok(Some(Arc::clone(cfg))),
            IsolatedSlotState::Failed(err) => Err(err.clone()),
        }
    }

    /// 读取已初始化的不可变隔离配置：
    /// - 已启用时返回同一份 `Arc<IsolatedRuntimeConfig>`；
    /// - 初始化失败时持续 fail-closed 返回原始错误；
    /// - 尚未初始化但 `env_is_set == true` 时 fail-closed 拒绝，绝不回退真实用户目录或触发隐式二次解析。
    pub(crate) fn get_initialized_with_env_flag(
        &self,
        env_is_set: bool,
    ) -> Result<Option<Arc<IsolatedRuntimeConfig>>, ipc::AppError> {
        match self.cell.get() {
            Some(IsolatedSlotState::Enabled(cfg)) => Ok(Some(Arc::clone(cfg))),
            Some(IsolatedSlotState::Failed(err)) => Err(err.clone()),
            Some(IsolatedSlotState::Disabled) => {
                if env_is_set {
                    Err(ipc::AppError::invalid_input(format!(
                        "检测到运行期出现未在启动阶段初始化的 {TURRET_ISOLATED_DATA_DIR_ENV}，已按 fail-closed 拒绝"
                    )))
                } else {
                    Ok(None)
                }
            }
            None => {
                if env_is_set {
                    Err(ipc::AppError::invalid_input(format!(
                        "{TURRET_ISOLATED_DATA_DIR_ENV} 已设置但隔离运行时未在启动阶段初始化，已按 fail-closed 拒绝"
                    )))
                } else {
                    Ok(None)
                }
            }
        }
    }
}

static PROCESS_ISOLATED_RUNTIME: IsolatedRuntimeSlot = IsolatedRuntimeSlot::new();

#[cfg(test)]
std::thread_local! {
    static TEST_ISOLATED_RUNTIME_OVERRIDE: std::cell::RefCell<
        Option<Result<Option<Arc<IsolatedRuntimeConfig>>, ipc::AppError>>,
    > = const { std::cell::RefCell::new(None) };
}

/// 测试专用线程局部隔离运行时覆盖守卫（零进程全局竞争、零环境变量污染，离开作用域自动还原）
#[cfg(test)]
pub(crate) struct ScopedTestIsolatedRuntimeGuard {
    previous: Option<Result<Option<Arc<IsolatedRuntimeConfig>>, ipc::AppError>>,
}

#[cfg(test)]
impl ScopedTestIsolatedRuntimeGuard {
    pub(crate) fn install(iso: Arc<IsolatedRuntimeConfig>) -> Self {
        let previous =
            TEST_ISOLATED_RUNTIME_OVERRIDE.with(|cell| cell.borrow_mut().replace(Ok(Some(iso))));
        Self { previous }
    }

    pub(crate) fn install_disabled() -> Self {
        let previous =
            TEST_ISOLATED_RUNTIME_OVERRIDE.with(|cell| cell.borrow_mut().replace(Ok(None)));
        Self { previous }
    }

    pub(crate) fn install_failed(err: ipc::AppError) -> Self {
        let previous =
            TEST_ISOLATED_RUNTIME_OVERRIDE.with(|cell| cell.borrow_mut().replace(Err(err)));
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for ScopedTestIsolatedRuntimeGuard {
    fn drop(&mut self) {
        let prev = self.previous.take();
        TEST_ISOLATED_RUNTIME_OVERRIDE.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

/// 检查当前进程是否设置了 `TURRET_ISOLATED_DATA_DIR` 环境变量（纯只读检测）
pub fn is_isolated_data_dir_env_set() -> bool {
    std::env::var_os(TURRET_ISOLATED_DATA_DIR_ENV).is_some()
}

/// 在桌面应用启动入口单次解析、校验并冻结全局隔离运行时配置（仅执行一次，后续全局复用）
pub fn init_process_isolated_runtime_once(
) -> Result<Option<Arc<IsolatedRuntimeConfig>>, ipc::AppError> {
    let raw = std::env::var_os(TURRET_ISOLATED_DATA_DIR_ENV);
    PROCESS_ISOLATED_RUNTIME.init_once_with(raw.as_deref())
}

/// 读取进程启动阶段已冻结的唯一不可变隔离配置（不重复解析与探针；隔离环境变量已设但未初始化时 fail-closed 报错）
pub fn get_initialized_isolated_runtime(
) -> Result<Option<Arc<IsolatedRuntimeConfig>>, ipc::AppError> {
    #[cfg(test)]
    if let Some(overridden) = TEST_ISOLATED_RUNTIME_OVERRIDE.with(|cell| cell.borrow().clone()) {
        return overridden;
    }
    PROCESS_ISOLATED_RUNTIME.get_initialized_with_env_flag(is_isolated_data_dir_env_set())
}

/// 为应用数据文件读写解析隔离模式下的预期钉住目录身份（P0-01 / P2-01）：
/// - 非隔离生产模式（未设置 `TURRET_ISOLATED_DATA_DIR`）返回 `Ok(None)`，由调用方 100% 沿用基线生产读写路径；
/// - 隔离模式未完成初始化时 fail-closed 返回 `Err`；
/// - 隔离模式已初始化时，强制要求目标文件父目录规范匹配 `<root>/app-data` 并返回启动期钉住的目录身份。
pub(crate) fn expected_isolated_app_data_dir_identity_for_file(
    file_path: &Path,
) -> Result<Option<crate::platform::FileIdentity>, ipc::AppError> {
    let Some(iso) = get_initialized_isolated_runtime()? else {
        return Ok(None);
    };
    let parent = file_path.parent().ok_or_else(|| {
        ipc::AppError::invalid_input(format!(
            "隔离模式下应用数据文件路径缺少父目录: '{}'",
            file_path.display()
        ))
    })?;
    let normalized_parent = normalize_lexical_path_for_nofollow(parent);
    if normalized_parent != iso.app_data_dir {
        let canonical_parent = fs::canonicalize(&normalized_parent).map_err(|err| {
            ipc::AppError::io_error(format!(
                "隔离模式下核验应用数据目录 '{}' 失败: {err}",
                normalized_parent.display()
            ))
        })?;
        if canonical_parent != iso.app_data_dir {
            return Err(ipc::AppError::invalid_input(format!(
                "拒绝在隔离应用数据目录 '{}' 之外访问持久化文件: '{}'",
                iso.app_data_dir.display(),
                file_path.display()
            )));
        }
    }
    Ok(Some(iso.app_data_dir_identity))
}

/// 纯函数解析并做词法级 fail-closed 校验 `TURRET_ISOLATED_DATA_DIR` 原始值：
/// - `None`：未启用隔离模式，返回 `Ok(None)`；
/// - `Some(raw)`：拒绝非 UTF-8、空串/纯空白、控制字符、相对路径、包含 `..` 及文件系统根目录。
pub fn parse_isolated_data_dir_value(
    raw: Option<&OsStr>,
) -> Result<Option<PathBuf>, ipc::AppError> {
    let Some(raw_os) = raw else {
        return Ok(None);
    };

    let raw_str = raw_os.to_str().ok_or_else(|| {
        ipc::AppError::invalid_input(format!(
            "{TURRET_ISOLATED_DATA_DIR_ENV} 必须为合法 UTF-8 路径"
        ))
    })?;

    if raw_str.trim().is_empty() {
        return Err(ipc::AppError::invalid_input(format!(
            "{TURRET_ISOLATED_DATA_DIR_ENV} 不能为空字符串或纯空白字符串"
        )));
    }

    if raw_str.chars().any(char::is_control) {
        return Err(ipc::AppError::invalid_input(format!(
            "{TURRET_ISOLATED_DATA_DIR_ENV} 不允许包含控制字符"
        )));
    }

    let path = PathBuf::from(raw_str);
    if !path.is_absolute() {
        return Err(ipc::AppError::invalid_input(format!(
            "{TURRET_ISOLATED_DATA_DIR_ENV} 必须为绝对路径: '{raw_str}'"
        )));
    }

    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(ipc::AppError::invalid_input(format!(
                "{TURRET_ISOLATED_DATA_DIR_ENV} 不允许包含上级目录穿越段 '..': '{raw_str}'"
            )));
        }
    }

    let normalized = normalize_lexical_path_for_nofollow(&path);
    if normalized.parent().is_none() {
        return Err(ipc::AppError::invalid_input(format!(
            "{TURRET_ISOLATED_DATA_DIR_ENV} 不允许直接指向文件系统根目录: '{raw_str}'"
        )));
    }

    Ok(Some(normalized))
}

/// 从给定环境变量值解析、fail-closed 校验并准备完整隔离运行时目录结构：
/// - `None`：未启用隔离模式，返回 `Ok(None)`；
/// - `Some(raw)`：规范化路径表示、排斥正式应用目录与符号链接、在任何写入或探针前校验根目录及全部子目录的 Git 边界、
///   验证已有 `git/gitconfig` 与 `git/system-gitconfig` 严格为空、验证已有 `app-data` 持久化文件防逃逸，并强制设置凭据目录私有权限。
pub fn prepare_isolated_runtime_from_value(
    raw: Option<&OsStr>,
) -> Result<Option<IsolatedRuntimeConfig>, ipc::AppError> {
    let Some(raw_root) = parse_isolated_data_dir_value(raw)? else {
        return Ok(None);
    };

    // 1. 创建前零磁盘触碰排斥正式应用数据目录，随后拒绝符号链接/重解析点、悬空祖先与 Git 仓库边界
    reject_overlapping_official_app_dirs(&raw_root, "根目录")?;
    reject_symlink_or_wrong_type(&raw_root, true, "根目录")?;
    validate_uncreated_ancestor_chain(&raw_root)?;
    let _pre_validated = validate_isolated_dir_git_boundary(&raw_root, "根目录")?;

    // 2. 创建根目录后再次核验非符号链接并规范化，同时复核正式目录排斥与 Git 仓库边界
    fs::create_dir_all(&raw_root).map_err(|err| {
        ipc::AppError::io_error(format!(
            "创建隔离根目录 '{}' 失败: {err}",
            raw_root.display()
        ))
    })?;
    reject_symlink_or_wrong_type(&raw_root, true, "根目录")?;

    let canonical_root = fs::canonicalize(&raw_root).map_err(|err| {
        ipc::AppError::io_error(format!(
            "规范化隔离根目录 '{}' 失败: {err}",
            raw_root.display()
        ))
    })?;
    reject_symlink_or_wrong_type(&canonical_root, true, "根目录")?;
    let canonical_root = validate_isolated_dir_git_boundary(&canonical_root, "根目录")?;

    // 3. 在任何文件写入或可写性探针之前，先对全部隔离子目录完成非链接校验、正式目录排斥与 Git 边界校验（P1-05）
    let app_data_dir = ensure_isolated_subdir(&canonical_root.join("app-data"), "应用数据目录")?;
    let home_dir = ensure_isolated_subdir(&canonical_root.join("home"), "HOME 目录")?;
    let xdg_config_home = ensure_isolated_subdir(&canonical_root.join("xdg"), "XDG 配置目录")?;
    let gnupg_home = ensure_isolated_subdir(&canonical_root.join("gnupg"), "GNUPGHOME 目录")?;
    let git_dir = ensure_isolated_subdir(&canonical_root.join("git"), "Git 配置目录")?;
    let keychain_dir = ensure_isolated_subdir(&canonical_root.join("keychain"), "凭据存储目录")?;
    let webview_dir = ensure_isolated_subdir(&canonical_root.join("webview"), "WebView 数据目录")?;
    let cache_dir = ensure_isolated_subdir(&canonical_root.join("caches"), "应用缓存目录")?;
    let log_dir = ensure_isolated_subdir(&canonical_root.join("logs"), "应用日志目录")?;
    let trash_dir = ensure_isolated_subdir(&canonical_root.join("trash"), "废纸篓隔离目录")?;

    // 4. 强制设置敏感隔离子目录私有权限（P2-05：`keychain` 与 `gnupg` 设为 POSIX 0o700）
    crate::platform::set_private_dir_permissions(&keychain_dir).map_err(|err| {
        ipc::AppError::io_error(format!(
            "设置隔离凭据存储目录 '{}' 私有权限失败: {err}",
            keychain_dir.display()
        ))
    })?;
    crate::platform::set_private_dir_permissions(&gnupg_home).map_err(|err| {
        ipc::AppError::io_error(format!(
            "设置隔离 GNUPGHOME 目录 '{}' 私有权限失败: {err}",
            gnupg_home.display()
        ))
    })?;

    // 5. 钉住 `<root>/app-data` 与 `<root>/git`，校验已有持久化文件防逃逸（P0-01）与空 Git 配置（P1-03）
    let pinned_app_data =
        crate::platform::open_pinned_directory_nofollow(&app_data_dir).map_err(|err| {
            ipc::AppError::io_error(format!(
                "钉住隔离应用数据目录 '{}' 句柄失败: {err}",
                app_data_dir.display()
            ))
        })?;
    validate_existing_isolated_app_data_files(&pinned_app_data, &app_data_dir)?;
    let app_data_dir_identity = pinned_app_data.identity();
    drop(pinned_app_data);

    let pinned_git_dir =
        crate::platform::open_pinned_directory_nofollow(&git_dir).map_err(|err| {
            ipc::AppError::io_error(format!(
                "钉住隔离 Git 配置目录 '{}' 句柄失败: {err}",
                git_dir.display()
            ))
        })?;
    let git_config_global = git_dir.join("gitconfig");
    let git_config_system = git_dir.join("system-gitconfig");
    ensure_isolated_empty_file(&pinned_git_dir, &git_config_global, "全局 Git 配置文件")?;
    ensure_isolated_empty_file(&pinned_git_dir, &git_config_system, "系统 Git 配置文件")?;
    drop(pinned_git_dir);

    // 6. 全部边界检查通过后，最后执行可写性探针（失败前绝不向非法仓库目录写入任何探针文件）
    verify_isolated_dir_writable(&canonical_root, "根目录")?;
    verify_isolated_dir_writable(&app_data_dir, "应用数据目录")?;
    verify_isolated_dir_writable(&keychain_dir, "凭据存储目录")?;
    verify_isolated_dir_writable(&webview_dir, "WebView 数据目录")?;
    verify_isolated_dir_writable(&trash_dir, "废纸篓隔离目录")?;

    Ok(Some(IsolatedRuntimeConfig {
        root_dir: canonical_root,
        app_data_dir,
        app_data_dir_identity,
        home_dir,
        xdg_config_home,
        gnupg_home,
        git_config_global,
        git_config_system,
        keychain_dir,
        webview_dir,
        cache_dir,
        log_dir,
        trash_dir,
    }))
}

/// 兼容入口：从当前进程 `TURRET_ISOLATED_DATA_DIR` 获取隔离配置（若进程已单次初始化则直接复用，不再重复解析）
pub fn resolve_isolated_runtime_from_env() -> Result<Option<IsolatedRuntimeConfig>, ipc::AppError> {
    if let Some(cfg) = PROCESS_ISOLATED_RUNTIME.cell.get() {
        return match cfg {
            IsolatedSlotState::Disabled => {
                if is_isolated_data_dir_env_set() {
                    Err(ipc::AppError::invalid_input(format!(
                        "检测到运行期出现未在启动阶段初始化的 {TURRET_ISOLATED_DATA_DIR_ENV}，已按 fail-closed 拒绝"
                    )))
                } else {
                    Ok(None)
                }
            }
            IsolatedSlotState::Enabled(iso) => Ok(Some((**iso).clone())),
            IsolatedSlotState::Failed(err) => Err(err.clone()),
        };
    }
    let raw = std::env::var_os(TURRET_ISOLATED_DATA_DIR_ENV);
    prepare_isolated_runtime_from_value(raw.as_deref())
}

/// 纯函数判定给定 `TURRET_ISOLATED_DATA_DIR` 值是否要求动态 WebView 窗口启用无痕存储（fail-closed）
pub fn should_enable_webview_incognito_from_value(
    raw: Option<&OsStr>,
) -> Result<bool, ipc::AppError> {
    Ok(parse_isolated_data_dir_value(raw)?.is_some())
}

/// 基于进程已初始化的隔离运行态判定动态 WebView 窗口是否应启用无痕模式（未初始化但设了环境变量时 fail-closed 报错）
pub fn should_enable_webview_incognito_from_env() -> Result<bool, ipc::AppError> {
    Ok(get_initialized_isolated_runtime()?.is_some())
}

/// 在隔离模式下将全部预声明 Tauri 窗口配置切换为 `incognito = true`（保留兼容导出）
pub fn apply_isolation_to_window_configs(windows: &mut [tauri::utils::config::WindowConfig]) {
    for window in windows {
        window.incognito = true;
    }
}

/// 在 `tauri::Builder::build(context)` 创建任何窗口之前，将隔离目录与无痕模式统一写入 Tauri 配置（P1-07）：
/// - 通过锁定版本 Tauri 原生 `app_directories_override` 将 `config` / `data` / `local_data` / `cache` / `log` 全部绑定至 `<root>`；
/// - 将所有预声明窗口设为 `incognito = true` 并显式绑定 `data_directory = Some(<root>/webview)`，
///   保证 macOS 使用 `WKWebsiteDataStore::nonPersistentDataStore`、Windows WebView2 使用 `<root>/webview` 且永不访问正式目录。
pub fn apply_isolation_to_tauri_config(
    config: &mut tauri::utils::config::Config,
    iso: &IsolatedRuntimeConfig,
) {
    config.app.app_directories_override =
        Some(tauri::utils::config::AppDirectoriesOverride::Directories(
            tauri::utils::config::AppDirectoryOverrides {
                config: Some(iso.app_data_dir.clone()),
                data: Some(iso.app_data_dir.clone()),
                local_data: Some(iso.webview_dir.clone()),
                cache: Some(iso.cache_dir.clone()),
                log: Some(iso.log_dir.clone()),
            },
        ));
    for window in &mut config.app.windows {
        window.incognito = true;
        window.data_directory = Some(iso.webview_dir.clone());
    }
}

/// 在创建任何窗口前将单次冻结的隔离配置统一挂载至指定服务实例集合（供独立单元测试模拟启动前挂载，P1-06）
#[cfg(test)]
pub(crate) fn mount_isolated_runtime_to_services(
    iso: &IsolatedRuntimeConfig,
    env_fix: &crate::env_fix::EnvFixState,
    repo_manager: &crate::repo_manager::RepoManager,
    watcher_registry: &Arc<crate::watcher::RepoWatcherRegistry>,
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<(), ipc::AppError> {
    // 1. 禁用真实登录 Shell 刷新并绑定进程级默认 Git 隔离变量（覆盖 `git --version` 探针与全部 ProcessRunner）
    env_fix.configure_isolation(iso.git_env_overrides());
    // 2. 原子挂载隔离文件凭据后端与 `<root>/app-data/ai-secret-metadata.json`（零原生 Keychain 调用）
    keychain.configure_isolated_runtime(&iso.keychain_dir, &iso.app_data_dir)?;
    // 3. 绑定仓库管理器的隔离书签目录、Git 隔离环境变量、监听注册表与冻结隔离废纸篓目录（P0-R7-06）
    repo_manager.set_watcher_registry(Arc::clone(watcher_registry));
    repo_manager.set_data_dir(&iso.app_data_dir);
    repo_manager.set_git_env_overrides(iso.git_env_overrides());
    repo_manager.mount_isolated_trash_dir(&iso.trash_dir)?;
    Ok(())
}

/// 在 Tauri 窗口创建之前，将单次冻结的隔离配置挂载至进程全局共享服务（`EnvFixState`、`KeychainManager`、`RepoManager`）
pub(crate) fn mount_isolated_runtime_to_shared_services(
    iso: &IsolatedRuntimeConfig,
) -> Result<(), ipc::AppError> {
    let env_fix = crate::env_fix::EnvFixState::shared();
    env_fix.configure_isolation(iso.git_env_overrides());
    // 在全局 KeychainManager 对外发布前直接以隔离后端和隔离元数据目录完成初始化（P2-02）
    let _keychain = crate::ai::keychain::KeychainManager::init_shared_isolated(
        &iso.keychain_dir,
        &iso.app_data_dir,
    )?;
    let repo_manager = crate::repo_manager::RepoManager::shared();
    repo_manager.set_watcher_registry(Arc::clone(crate::watcher::RepoWatcherRegistry::shared()));
    repo_manager.set_data_dir(&iso.app_data_dir);
    repo_manager.set_git_env_overrides(iso.git_env_overrides());
    repo_manager.mount_isolated_trash_dir(&iso.trash_dir)?;
    Ok(())
}

#[cfg(test)]
#[path = "isolation_tests.rs"]
mod tests;
