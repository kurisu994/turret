use super::*;

/// 仅测试用：单条数据目录访问记录（操作标签，目标路径）
#[cfg(test)]
type TestDataDirAccessEntry = (String, PathBuf);

/// 仅测试用：实例数据目录访问日志弱引用
#[cfg(test)]
type TestDataDirAccessLogWeak = std::sync::Weak<StdMutex<Vec<TestDataDirAccessEntry>>>;

/// 仅测试用：诱饵目录读写命中快照 `(read_hits, write_hits)`
#[cfg(test)]
pub(crate) type TestDecoyHitPair = (Vec<TestDataDirAccessEntry>, Vec<TestDataDirAccessEntry>);

/// 仅测试用：已注册诱饵应用数据目录监测条目（记录原始/规范路径与读写命中证据，W3A-R3-P1-12）
#[cfg(test)]
#[derive(Debug)]
struct TestDecoyDirEntry {
    raw_dir: PathBuf,
    canonical_dir: PathBuf,
    read_hits: Vec<TestDataDirAccessEntry>,
    write_hits: Vec<TestDataDirAccessEntry>,
}

/// 仅测试用：全局测试诱饵目录监测表与 `bookmark_lock -> 实例访问日志` 弱引用映射（零平台条件编译）
#[cfg(test)]
#[derive(Default)]
struct TestDataDirAuditRegistry {
    next_decoy_id: u64,
    decoys: HashMap<u64, TestDecoyDirEntry>,
    bookmark_lock_logs: HashMap<usize, TestDataDirAccessLogWeak>,
}

#[cfg(test)]
fn shared_test_data_dir_audit_registry() -> &'static StdMutex<TestDataDirAuditRegistry> {
    static REGISTRY: OnceLock<StdMutex<TestDataDirAuditRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| StdMutex::new(TestDataDirAuditRegistry::default()))
}

#[cfg(test)]
fn test_path_is_within_or_equal(candidate: &std::path::Path, base: &std::path::Path) -> bool {
    candidate == base || candidate.starts_with(base)
}

#[cfg(test)]
fn test_normalize_audit_path(path: &std::path::Path) -> PathBuf {
    if let Ok(canon) = normalize_path_lexical_and_canonical(path) {
        return canon;
    }
    if !path.is_absolute() {
        if let Ok(cwd) = std::env::current_dir() {
            let joined = cwd.join(path);
            if let Ok(canon) = normalize_path_lexical_and_canonical(&joined) {
                return canon;
            }
            return joined;
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
fn test_path_matches_decoy_dir(
    target_raw: &std::path::Path,
    target_canon: &std::path::Path,
    decoy_raw: &std::path::Path,
    decoy_canon: &std::path::Path,
) -> bool {
    if test_path_is_within_or_equal(target_canon, decoy_canon)
        || test_path_is_within_or_equal(target_raw, decoy_raw)
    {
        return true;
    }
    if crate::platform::current_platform() == crate::platform::PlatformTarget::Windows {
        let normalize_win = |p: &std::path::Path| {
            let s = p.to_string_lossy();
            let stripped = s
                .strip_prefix(r"\\?\UNC\")
                .map(|rest| format!(r"\\{rest}"))
                .or_else(|| s.strip_prefix(r"\\?\").map(ToString::to_string))
                .unwrap_or_else(|| s.into_owned());
            crate::platform::normalize_os_path(&stripped, crate::platform::PlatformTarget::Windows)
                .git_path
                .to_ascii_lowercase()
        };
        let t = normalize_win(target_canon);
        let d = normalize_win(decoy_canon);
        let d_prefix = if d.ends_with('/') {
            d.clone()
        } else {
            format!("{d}/")
        };
        return t == d || t.starts_with(&d_prefix);
    }
    false
}

#[cfg(test)]
fn record_decoy_hits_locked(
    registry: &mut TestDataDirAuditRegistry,
    op_label: &str,
    target_raw: &std::path::Path,
    target_canon: &std::path::Path,
    is_write: bool,
) {
    for entry in registry.decoys.values_mut() {
        if test_path_matches_decoy_dir(
            target_raw,
            target_canon,
            &entry.raw_dir,
            &entry.canonical_dir,
        ) {
            let hit = (op_label.to_string(), target_canon.to_path_buf());
            if is_write {
                entry.write_hits.push(hit);
            } else {
                entry.read_hits.push(hit);
            }
        }
    }
}

/// `AppState` 构造期冻结的废纸篓投递策略（P0-07：杜绝运行期重复解析 env 与隔离态误进真实系统废纸篓）
#[derive(Debug, Clone)]
enum AppTrashPolicy {
    /// 遵循进程启动阶段单次冻结的隔离运行态；若未启用隔离模式且未配置独立数据目录则走系统废纸篓
    ProcessDefault,
    /// 显式隔离 `AppState`（经 `with_data_dir` / `with_env_and_data_dir` 冻结，绝不回落真实系统废纸篓）
    Isolated(Result<PathBuf, ipc::AppError>),
}

/// 校验并冻结显式隔离 `data_dir` 对应的隔离废纸篓目录（保留合法尾空格路径，仅拦截空串/纯空白/控制字符与符号链接/非目录，P0-07）
pub(crate) fn freeze_isolated_trash_dir(
    data_dir: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    if data_dir.as_os_str().is_empty() {
        return Err(ipc::AppError::invalid_input(
            "隔离应用数据目录为空，拒绝解析废纸篓目标",
        ));
    }
    if let Some(text) = data_dir.to_str() {
        if text.trim().is_empty() {
            return Err(ipc::AppError::invalid_input(
                "隔离应用数据目录不能为纯空白字符串，拒绝解析废纸篓目标",
            ));
        }
        if text.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "隔离应用数据目录包含控制字符，拒绝解析废纸篓目标",
            ));
        }
    } else if data_dir.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(ipc::AppError::invalid_input(
            "隔离应用数据目录包含 NUL 字节，拒绝解析废纸篓目标",
        ));
    }
    // 若目录已存在则立即校验不是符号链接/重解析点或普通文件
    match std::fs::symlink_metadata(data_dir) {
        Ok(meta) => {
            let is_reparse = crate::platform::is_symlink_or_reparse_point(data_dir).map_err(|err| {
                ipc::AppError::io_error(format!(
                    "校验隔离应用数据目录 '{}' 属性失败，已拒绝执行: {err}",
                    data_dir.display()
                ))
            })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                return Err(ipc::AppError::invalid_input(format!(
                    "隔离应用数据目录 '{}' 不是合法常规目录，已拒绝执行并禁止回落真实废纸篓",
                    data_dir.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离应用数据目录 '{}' 失败，已拒绝执行: {err}",
                data_dir.display()
            )));
        }
    }
    Ok(data_dir.join("trash"))
}

/// 校验并冻结显式传入的隔离废纸篓目录路径（如 `IsolatedRuntimeConfig.trash_dir`，保留目录本身而非再拼 `/trash`，P0-R7-06）
pub(crate) fn freeze_explicit_isolated_trash_dir(
    trash_dir: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    if trash_dir.as_os_str().is_empty() {
        return Err(ipc::AppError::invalid_input(
            "隔离废纸篓目录为空，拒绝绑定废纸篓目标",
        ));
    }
    if let Some(text) = trash_dir.to_str() {
        if text.trim().is_empty() {
            return Err(ipc::AppError::invalid_input(
                "隔离废纸篓目录不能为纯空白字符串，拒绝绑定废纸篓目标",
            ));
        }
        if text.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "隔离废纸篓目录包含控制字符，拒绝绑定废纸篓目标",
            ));
        }
    } else if trash_dir.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(ipc::AppError::invalid_input(
            "隔离废纸篓目录包含 NUL 字节，拒绝绑定废纸篓目标",
        ));
    }
    if let Some(parent) = trash_dir.parent() {
        if !parent.as_os_str().is_empty() {
            match std::fs::symlink_metadata(parent) {
                Ok(meta) => {
                    let is_reparse = crate::platform::is_symlink_or_reparse_point(parent)
                        .map_err(|err| {
                            ipc::AppError::io_error(format!(
                                "校验隔离废纸篓父目录 '{}' 属性失败，已拒绝绑定: {err}",
                                parent.display()
                            ))
                        })?;
                    if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                        return Err(ipc::AppError::invalid_input(format!(
                            "隔离废纸篓父目录 '{}' 不是合法常规目录，已拒绝绑定并禁止回落真实废纸篓",
                            parent.display()
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(ipc::AppError::io_error(format!(
                        "检查隔离废纸篓父目录 '{}' 失败，已拒绝绑定: {err}",
                        parent.display()
                    )));
                }
            }
        }
    }
    match std::fs::symlink_metadata(trash_dir) {
        Ok(meta) => {
            let is_reparse =
                crate::platform::is_symlink_or_reparse_point(trash_dir).map_err(|err| {
                    ipc::AppError::io_error(format!(
                        "校验隔离废纸篓目录 '{}' 属性失败，已拒绝绑定: {err}",
                        trash_dir.display()
                    ))
                })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                return Err(ipc::AppError::invalid_input(format!(
                    "隔离废纸篓目录 '{}' 不是合法常规目录，已拒绝绑定并禁止回落真实废纸篓",
                    trash_dir.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离废纸篓目录 '{}' 失败，已拒绝绑定: {err}",
                trash_dir.display()
            )));
        }
    }
    Ok(trash_dir.to_path_buf())
}

/// 核验并安全准备隔离废纸篓目录（非符号链接常规目录；父目录非法或目标被替换为文件/符号链接时 fail-closed 拒绝）
pub(crate) fn ensure_isolated_trash_dir_ready(
    trash_dir: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    let parent = trash_dir.parent().ok_or_else(|| {
        ipc::AppError::invalid_input("隔离废纸篓目录缺少父目录，拒绝执行")
    })?;
    match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            let is_reparse =
                crate::platform::is_symlink_or_reparse_point(parent).map_err(|err| {
                    ipc::AppError::io_error(format!(
                        "校验隔离数据父目录 '{}' 属性失败: {err}",
                        parent.display()
                    ))
                })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                return Err(ipc::AppError::invalid_input(format!(
                    "隔离数据父目录 '{}' 不是合法常规目录，已拒绝废纸篓操作",
                    parent.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(parent).map_err(|create_err| {
                ipc::AppError::io_error(format!(
                    "创建隔离数据目录 '{}' 失败: {create_err}",
                    parent.display()
                ))
            })?;
        }
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离数据父目录 '{}' 失败: {err}",
                parent.display()
            )));
        }
    }

    match std::fs::symlink_metadata(trash_dir) {
        Ok(meta) => {
            let is_reparse =
                crate::platform::is_symlink_or_reparse_point(trash_dir).map_err(|err| {
                    ipc::AppError::io_error(format!(
                        "校验隔离废纸篓目录 '{}' 属性失败: {err}",
                        trash_dir.display()
                    ))
                })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                return Err(ipc::AppError::invalid_input(format!(
                    "隔离废纸篓目录 '{}' 不是合法常规目录，已拒绝执行并保留原文件",
                    trash_dir.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(trash_dir).map_err(|create_err| {
                ipc::AppError::io_error(format!(
                    "创建隔离废纸篓目录 '{}' 失败: {create_err}",
                    trash_dir.display()
                ))
            })?;
        }
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离废纸篓目录 '{}' 失败: {err}",
                trash_dir.display()
            )));
        }
    }

    Ok(trash_dir.to_path_buf())
}

/// 应用级共享后端状态（聚合环境修复、`RepoManager`、`RepoWatcherRegistry` 与冻结的废纸篓投递策略）
///
/// 注：原生文件系统监听（`notify` crate）因本波次 `src-tauri/Cargo.toml` 冻结暂不新增，
/// 留待冻结变更审批后再平滑接入；当前生产路径已通过 `RepoWatcherRegistry` 完成
/// `repo_open` 自动启动监听、窗口回焦校验与 `repo_close` 停机回收接线。
#[derive(Debug, Clone)]
pub struct AppState {
    pub env_fix: crate::env_fix::EnvFixState,
    pub repo_manager: Arc<crate::repo_manager::RepoManager>,
    pub watcher_registry: Arc<crate::watcher::RepoWatcherRegistry>,
    pub undo_stack: Arc<crate::undo_stack::UndoStackStore>,
    trash_policy: AppTrashPolicy,
    /// 仅测试用：与所属 `RepoManager` 共享的持久化应用数据目录访问审计日志（W3A-R3-P1-12）
    #[cfg(test)]
    data_dir_access_log: Arc<StdMutex<Vec<(String, PathBuf)>>>,
}

impl AppState {
    /// 获取进程级全局共享 `AppState`（与各子模块 `shared()` 单例同源，兼容无 Tauri 运行时的单测与冒烟入口）
    pub fn shared() -> Self {
        let repo_manager = Arc::clone(crate::repo_manager::RepoManager::shared());
        let watcher_registry = Arc::clone(crate::watcher::RepoWatcherRegistry::shared());
        repo_manager.set_watcher_registry(Arc::clone(&watcher_registry));
        let undo_stack = Arc::clone(repo_manager.undo_stack());
        #[cfg(test)]
        let data_dir_access_log = repo_manager.test_data_dir_access_log_handle();
        Self {
            env_fix: crate::env_fix::EnvFixState::shared().clone(),
            repo_manager,
            watcher_registry,
            undo_stack,
            trash_policy: AppTrashPolicy::ProcessDefault,
            #[cfg(test)]
            data_dir_access_log,
        }
    }

    /// 构造独立隔离的 `AppState` 实例（供测试验证打开/监听/关闭完整生命周期）
    pub fn new(env_fix: crate::env_fix::EnvFixState) -> Self {
        let repo_manager = crate::repo_manager::RepoManager::new_shared(env_fix.clone());
        let watcher_registry = crate::watcher::RepoWatcherRegistry::new_shared();
        repo_manager.set_watcher_registry(Arc::clone(&watcher_registry));
        let undo_stack = Arc::clone(repo_manager.undo_stack());
        #[cfg(test)]
        let data_dir_access_log = repo_manager.test_data_dir_access_log_handle();
        Self {
            env_fix,
            repo_manager,
            watcher_registry,
            undo_stack,
            trash_policy: AppTrashPolicy::ProcessDefault,
            #[cfg(test)]
            data_dir_access_log,
        }
    }

    /// 构造绑定指定应用数据目录的独立隔离 `AppState` 实例（供书签持久化与多仓窗口生命周期集成测试使用）
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_and_data_dir(crate::env_fix::EnvFixState::new(), data_dir)
    }

    /// 构造绑定指定环境状态与独立应用数据目录的隔离 `AppState` 实例（统一挂载独立 `RepoWatcherRegistry` 并冻结隔离废纸篓目录）
    pub fn with_env_and_data_dir(
        env_fix: crate::env_fix::EnvFixState,
        data_dir: impl Into<PathBuf>,
    ) -> Self {
        let data_dir_buf: PathBuf = data_dir.into();
        let watcher_registry = crate::watcher::RepoWatcherRegistry::new_shared();
        let repo_manager = crate::repo_manager::RepoManager::with_env_data_dir_and_watcher_shared(
            env_fix.clone(),
            data_dir_buf,
            Arc::clone(&watcher_registry),
        );
        let undo_stack = Arc::clone(repo_manager.undo_stack());
        #[cfg(test)]
        let data_dir_access_log = repo_manager.test_data_dir_access_log_handle();
        // 与 RepoManager 共享构造期单次冻结结果（P0-07：确保冻结失败状态在 AppState 与独立 RepoHandle 入口 100% 同源传递）
        let frozen_trash = match repo_manager.isolated_trash_policy() {
            crate::repo_manager::IsolatedTrashPolicy::IsolatedDir(dir) => Ok(dir.clone()),
            crate::repo_manager::IsolatedTrashPolicy::FreezeFailed(err) => Err(err.clone()),
            crate::repo_manager::IsolatedTrashPolicy::NotExplicitlyIsolated => Err(
                ipc::AppError::internal_error("隔离 AppState 缺少冻结的废纸篓策略，已拒绝执行"),
            ),
        };
        Self {
            env_fix,
            repo_manager,
            watcher_registry,
            undo_stack,
            trash_policy: AppTrashPolicy::Isolated(frozen_trash),
            #[cfg(test)]
            data_dir_access_log,
        }
    }

    /// 解析当前 `AppState` 绑定的应用数据目录，供同实例布局读写入口使用（未绑定目录且未初始化隔离运行时按 fail-closed 拒绝）
    fn resolve_state_layout_data_dir(&self) -> Result<PathBuf, ipc::AppError> {
        if let Some(configured) = self.repo_manager.configured_data_dir() {
            return Ok(configured);
        }
        if let Some(iso) = get_initialized_isolated_runtime()? {
            return Ok(iso.app_data_dir.clone());
        }
        Err(ipc::AppError::io_error(
            "当前 AppState 未绑定应用数据目录，已拒绝读取或写入布局文件",
        ))
    }

    /// 在当前 `AppState` 绑定的应用数据目录上加载指定窗口与仓库的布局快照（W3A-R3-P1-12）
    pub fn layout_load_in_state(
        &self,
        repo_id: Option<String>,
        window_kind: ipc::WindowKind,
    ) -> Result<ipc::LayoutSnapshot, ipc::AppError> {
        let dir = self.resolve_state_layout_data_dir()?;
        super::layout_io::layout_load_in_state_with_dir(self, &dir, repo_id, window_kind)
    }

    /// 在当前 `AppState` 绑定的应用数据目录上原子保存布局快照（W3A-R3-P1-12）
    pub fn layout_save_in_state(&self, layout: ipc::LayoutSnapshot) -> Result<(), ipc::AppError> {
        let dir = self.resolve_state_layout_data_dir()?;
        super::layout_io::layout_save_in_state_with_dir(self, &dir, layout)
    }

    /// 在当前 `AppState` 同一个实例上执行共享双向 IPC 冒烟校验并返回结构化报告（W3A-R3-P1-12）
    pub async fn execute_ipc_smoke_report_in_state(
        &self,
        app_data_dir: Result<PathBuf, String>,
        main_window_label: Option<String>,
        mode: &str,
    ) -> Result<IpcSmokeReport, ipc::AppError> {
        super::smoke_report::execute_ipc_smoke_report_in_state(
            self,
            app_data_dir,
            main_window_label,
            mode,
        )
        .await
    }

    /// 仅测试用：将本次持久化应用数据目录/文件访问记入当前实例访问日志并触发全局诱饵监测（W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn record_test_data_dir_access(
        &self,
        op_label: &str,
        target_path: &std::path::Path,
        is_write: bool,
    ) {
        Self::record_test_data_dir_access_for_log(
            &self.data_dir_access_log,
            op_label,
            target_path,
            is_write,
        );
    }

    /// 仅测试用：获取当前 `AppState`（含共享 `RepoManager`）累积的数据目录访问日志快照（W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn data_dir_access_log_snapshot(&self) -> Vec<(String, PathBuf)> {
        lock_mutex(&self.data_dir_access_log).clone()
    }

    /// 仅测试用：仅登记全局诱饵目录监测（用于不携带 `AppState` 的纯目录读写入口，W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn record_test_data_dir_access_global(
        op_label: &str,
        target_path: &std::path::Path,
        is_write: bool,
    ) {
        let target_canon = test_normalize_audit_path(target_path);
        let mut reg = lock_mutex(shared_test_data_dir_audit_registry());
        record_decoy_hits_locked(&mut reg, op_label, target_path, &target_canon, is_write);
    }

    /// 仅测试用：向指定实例访问日志登记本次访问并同步检查全局诱饵目录监测表（严格不嵌套持锁，W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn record_test_data_dir_access_for_log(
        log: &Arc<StdMutex<Vec<(String, PathBuf)>>>,
        op_label: &str,
        target_path: &std::path::Path,
        is_write: bool,
    ) {
        let target_canon = test_normalize_audit_path(target_path);
        {
            let mut log_guard = lock_mutex(log);
            log_guard.push((op_label.to_string(), target_canon.clone()));
        }
        let mut reg = lock_mutex(shared_test_data_dir_audit_registry());
        record_decoy_hits_locked(&mut reg, op_label, target_path, &target_canon, is_write);
    }

    /// 仅测试用：将 `RepoManager::bookmark_lock` 地址与实例访问日志弱引用关联，使后台阻塞书签读写也能回写同实例日志（W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn register_test_bookmark_lock_log(
        lock_key: usize,
        log: std::sync::Weak<StdMutex<Vec<(String, PathBuf)>>>,
    ) {
        let mut reg = lock_mutex(shared_test_data_dir_audit_registry());
        reg.bookmark_lock_logs.insert(lock_key, log);
    }

    /// 仅测试用：在 `RepoManager` 析构时清理对应的 `bookmark_lock` 访问日志弱引用（W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn unregister_test_bookmark_lock_log(lock_key: usize) {
        let mut reg = lock_mutex(shared_test_data_dir_audit_registry());
        reg.bookmark_lock_logs.remove(&lock_key);
    }

    /// 仅测试用：通过书签锁地址定位所属实例访问日志并同步登记全局诱饵监测（严守不嵌套持锁，W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn record_test_bookmark_access_by_lock(
        lock_key: Option<usize>,
        op_label: &str,
        target_path: &std::path::Path,
        is_write: bool,
    ) {
        let target_canon = test_normalize_audit_path(target_path);
        let maybe_log = {
            let mut reg = lock_mutex(shared_test_data_dir_audit_registry());
            record_decoy_hits_locked(&mut reg, op_label, target_path, &target_canon, is_write);
            lock_key.and_then(|key| {
                reg.bookmark_lock_logs
                    .get(&key)
                    .and_then(std::sync::Weak::upgrade)
            })
        };
        if let Some(log) = maybe_log {
            let mut log_guard = lock_mutex(&log);
            log_guard.push((op_label.to_string(), target_canon));
        }
    }

    /// 仅测试用：注册一个测试诱饵应用数据目录，返回供核验与注销使用的唯一监测令牌（W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn register_test_decoy_dir(decoy_dir: &std::path::Path) -> u64 {
        let canonical_dir = test_normalize_audit_path(decoy_dir);
        let mut reg = lock_mutex(shared_test_data_dir_audit_registry());
        reg.next_decoy_id = reg.next_decoy_id.saturating_add(1).max(1);
        let id = reg.next_decoy_id;
        reg.decoys.insert(
            id,
            TestDecoyDirEntry {
                raw_dir: decoy_dir.to_path_buf(),
                canonical_dir,
                read_hits: Vec::new(),
                write_hits: Vec::new(),
            },
        );
        id
    }

    /// 仅测试用：注销已注册的测试诱饵应用数据目录监测（W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn unregister_test_decoy_dir(token_id: u64) {
        let mut reg = lock_mutex(shared_test_data_dir_audit_registry());
        reg.decoys.remove(&token_id);
    }

    /// 仅测试用：快照指定诱饵目录令牌累积的 `(read_hits, write_hits)` 证据列表（W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn snapshot_test_decoy_hits(token_id: u64) -> TestDecoyHitPair {
        let reg = lock_mutex(shared_test_data_dir_audit_registry());
        reg.decoys
            .get(&token_id)
            .map(|entry| (entry.read_hits.clone(), entry.write_hits.clone()))
            .unwrap_or_default()
    }

    /// 按当前冻结的 `AppState`、`RepoManager` 挂载策略与进程隔离运行态解析显式废纸篓投递目标（P0-07 / P1-N01 / P0-R7-06 / P1-R8-02）：
    /// - 显式隔离 `AppState`（`with_data_dir` / `with_env_and_data_dir`）强制投递至冻结隔离目录，若后续通过 `mount_isolated_runtime_to_services` 更新了 `RepoManager` 隔离策略，则严格以 `RepoManager` 最新冻结策略为准（失败一律 fail-closed）；
    /// - 经 `mount_isolated_runtime_to_services` / `mount_isolated_runtime_to_shared_services` 挂载的隔离实例同步冻结在 `repo_manager.isolated_trash_policy()`，严格路由至该实例隔离废纸篓；
    /// - `ProcessDefault` 若进程启用了显式隔离运行时（`TURRET_ISOLATED_DATA_DIR`）走进程隔离目录；
    /// - 若当前 `env_fix` 已启用 D0 隔离模式却未绑定任何可信隔离废纸篓目录，按 fail-closed 拒绝，绝不回落真实系统废纸篓；
    /// - 正式桌面非隔离启动（即使设置了常规应用数据目录 `set_data_dir`）才返回真实系统废纸篓 `TrashTarget::System`。
    pub fn resolve_trash_target(&self) -> Result<crate::platform::TrashTarget, ipc::AppError> {
        let process_iso = crate::get_initialized_isolated_runtime()?;
        let repo_policy = self.repo_manager.isolated_trash_policy();
        match &self.trash_policy {
            AppTrashPolicy::Isolated(Err(err)) => Err(err.clone()),
            AppTrashPolicy::Isolated(Ok(cached_trash_dir)) => match repo_policy {
                crate::repo_manager::IsolatedTrashPolicy::FreezeFailed(err) => Err(err),
                crate::repo_manager::IsolatedTrashPolicy::IsolatedDir(mgr_trash_dir) => {
                    #[cfg(test)]
                    self.record_test_data_dir_access("resolve_trash_target", &mgr_trash_dir, false);
                    let ready = ensure_isolated_trash_dir_ready(&mgr_trash_dir)?;
                    Ok(crate::platform::TrashTarget::IsolatedDir(ready))
                }
                crate::repo_manager::IsolatedTrashPolicy::NotExplicitlyIsolated => {
                    #[cfg(test)]
                    self.record_test_data_dir_access(
                        "resolve_trash_target",
                        cached_trash_dir,
                        false,
                    );
                    let ready = ensure_isolated_trash_dir_ready(cached_trash_dir)?;
                    Ok(crate::platform::TrashTarget::IsolatedDir(ready))
                }
            },
            AppTrashPolicy::ProcessDefault => match repo_policy {
                crate::repo_manager::IsolatedTrashPolicy::IsolatedDir(trash_dir) => {
                    #[cfg(test)]
                    self.record_test_data_dir_access("resolve_trash_target", &trash_dir, false);
                    let ready = ensure_isolated_trash_dir_ready(&trash_dir)?;
                    Ok(crate::platform::TrashTarget::IsolatedDir(ready))
                }
                crate::repo_manager::IsolatedTrashPolicy::FreezeFailed(err) => Err(err),
                crate::repo_manager::IsolatedTrashPolicy::NotExplicitlyIsolated => {
                    if let Some(iso) = process_iso {
                        #[cfg(test)]
                        self.record_test_data_dir_access(
                            "resolve_trash_target",
                            &iso.trash_dir,
                            false,
                        );
                        let ready = ensure_isolated_trash_dir_ready(&iso.trash_dir)?;
                        return Ok(crate::platform::TrashTarget::IsolatedDir(ready));
                    }
                    if self.env_fix.is_d0_isolated() {
                        return Err(ipc::AppError::invalid_input(
                            "当前隔离实例已启用 D0 隔离模式，但未绑定可信隔离废纸篓目录，已按 fail-closed 拒绝回落真实系统废纸篓",
                        ));
                    }
                    Ok(crate::platform::TrashTarget::System)
                }
            },
        }
    }

    /// 注入隔离 Git 子进程环境变量覆盖（如独立 `HOME`、`GIT_CONFIG_GLOBAL`、`GIT_CONFIG_NOSYSTEM=1`，P1-10）
    pub fn set_git_env_overrides(&self, envs: Vec<(std::ffi::OsString, std::ffi::OsString)>) {
        self.repo_manager.set_git_env_overrides(envs);
    }

    /// 打开本地仓库并在活跃 Tokio runtime 内自动注册并启动对应 `RepoWatcher`，
    /// 同时异步记录最近仓库与窗口绑定；若启动监听失败则回收未引用资源。
    pub async fn open_repo(
        &self,
        path: &std::path::Path,
    ) -> Result<ipc::RepoSnapshot, ipc::AppError> {
        self.open_repo_for_window(path, None).await
    }

    /// 在指定窗口标签下打开本地仓库（P1-03：支持同仓聚焦已有窗口与窗口切仓释放旧仓资源）
    pub async fn open_repo_for_window(
        &self,
        path: &std::path::Path,
        window_label: Option<&str>,
    ) -> Result<ipc::RepoSnapshot, ipc::AppError> {
        self.open_repo_for_window_with_app(path, window_label, None)
            .await
    }

    /// 在调用方真实窗口标签与可选 Tauri `AppHandle` 上下文中打开本地仓库（P1-03 / P1-05 / P2-07）：
    /// - 存在调用方窗口标签或 Tauri 运行时：先在 `.await` 前同步确定调用方窗口标签；
    ///   若目标仓已被其他窗口打开则聚焦该已有窗口且不破坏调用方既有绑定；
    ///   否则绑定到调用方窗口、原子摘除并释放调用方旧仓的未引用 watcher/句柄/预览/在途任务；
    /// - 无窗口标签且无 Tauri 运行时（兼容历史无头 M1.0 并发测试）：复用两阶段 `focus_or_open_repo_in_state`
    ///   优先绑定 `"main"` 并在已占用时自动分配不冲突窗口标签，避免并发测试互相关闭彼此仓库。
    pub async fn open_repo_for_window_with_app(
        &self,
        path: &std::path::Path,
        window_label: Option<&str>,
        app: Option<&tauri::AppHandle>,
    ) -> Result<ipc::RepoSnapshot, ipc::AppError> {
        let explicit_window = window_label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(ToString::to_string);

        // 在首次 .await 前同步捕获调用方窗口标签，避免异步等待期间焦点漂移
        let caller_window = match explicit_window {
            Some(label) => Some(label),
            None => app.map(resolve_active_window_label_from_app),
        };

        let Some(caller_label) = caller_window else {
            let response = focus_or_open_repo_in_state(
                self,
                ipc::WindowFocusRequest {
                    path: path.to_string_lossy().into_owned(),
                    preferred_window_label: Some(DEFAULT_MAIN_WINDOW_LABEL.to_string()),
                    request_id: format!("repo-open-{}", uuid::Uuid::new_v4()),
                },
                None,
            )
            .await?;
            if let Some(snapshot) = response.snapshot {
                return Ok(snapshot);
            }
            let (_handle, snapshot) = self.repo_manager.open_repo_handle(path, None).await?;
            return Ok(snapshot);
        };

        let (handle, snapshot) = self.repo_manager.open_repo_handle(path, None).await?;
        let repo_id = handle.repo_id().to_string();

        // 同仓已被其他窗口打开时，统一执行聚焦已有窗口并保留调用方窗口自身绑定
        if let Some(existing_label) = self.repo_manager.window_label_for_repo(&repo_id) {
            if existing_label != caller_label {
                ensure_watcher_started_for_handle(self, &handle)?;
                if let Some(app_handle) = app {
                    focus_existing_tauri_window(app_handle, &existing_label)?;
                }
                let _ = self.repo_manager.record_recent_repo_async(&handle).await;
                return Ok(snapshot);
            }
        }

        // 仅在活跃 Tokio runtime 下自动启动后台监听；若监听启动失败且无既有窗口引用则原子回收会话
        if let Err(err) = ensure_watcher_started_for_handle(self, &handle) {
            if self.repo_manager.window_label_for_repo(&repo_id).is_none() {
                if let Some(closed) = self.repo_manager.close_repo_session(&repo_id) {
                    finalize_closed_repo_session(&closed).await;
                }
            }
            return Err(err);
        }

        // 原子切换调用方窗口绑定，并在旧仓无其他窗口引用时摘除其会话/句柄/watcher 并在锁外释放
        if let Some(prev_closed) = self
            .repo_manager
            .bind_window_repo_and_release_previous(&caller_label, &repo_id)
        {
            finalize_closed_repo_session(&prev_closed).await;
        }

        // P2-07：异步非阻塞写入最近打开记录，避免阻塞 Tokio 工作线程
        let _ = self.repo_manager.record_recent_repo_async(&handle).await;
        Ok(snapshot)
    }

    /// 关闭指定已打开仓库（P1-05）：原子一次性摘除当前代次会话、句柄、窗口映射与对应 `RepoWatcher` 实例，
    /// 随后取消该仓所有在途 AI 与写操作、清理图片预览，并在锁外等待被摘除的具体 watcher 实例彻底停机。
    pub async fn close_repo(&self, repo_id: &str) -> Result<bool, ipc::AppError> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return Err(ipc::AppError::invalid_input(
                "Repository id must not be empty",
            ));
        }
        if let Some(closed_session) = self.repo_manager.close_repo_session(trimmed) {
            let had_handle = closed_session.handle.is_some();
            finalize_closed_repo_session(&closed_session).await;
            return Ok(had_handle);
        }
        let _ = cancel_ai_generations_for_repo(trimmed);
        let _ = cancel_operations_for_repo(trimmed);
        let _ = crate::git::reader::release_image_previews_for_repo(trimmed);
        Ok(false)
    }
}
