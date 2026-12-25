//! 显式隔离启动模式专用的本地文件凭据后端（仅用于 D0 桌面验收假凭据，绝不用于生产真实密钥，也绝不触碰 macOS Keychain / Windows Credential Manager）

use std::io::{ErrorKind, Read};

use super::*;

static NEXT_ISOLATED_KC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 隔离凭据临时文件独占清理守卫：仅在 `create_private_file_new` 成功后激活，防止写入失败残留明文临时文件
struct OwnedIsolatedKeychainTempGuard {
    path: PathBuf,
    armed: bool,
}

impl OwnedIsolatedKeychainTempGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedIsolatedKeychainTempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 受控隔离文件凭据后端（仅允许用于 D0 显式隔离启动与桌面验收假凭据，严禁存放真实生产密钥）：
/// - 初始化时通过 `platform::open_pinned_directory_nofollow` 固定 `<root>/keychain/` 内核目录句柄与底层节点身份，并强制私有目录权限（POSIX `0o700`）；
/// - `set_secret`、`get_secret`、`delete_secret` 三者统一基于固定目录身份与非跟随受约束子文件操作执行，
///   目录身份变化、成为符号链接/重解析点或目标为多硬链接文件时立即拒绝；
/// - 凭据文件以私有权限（POSIX `0o600`）原子写入，全程绝不调用 `platform::os_keychain_*`。
pub struct IsolatedFileKeychainBackend {
    root_dir: PathBuf,
    pinned_dir: platform::PinnedDirectoryHandle,
    io_lock: Mutex<()>,
}

impl fmt::Debug for IsolatedFileKeychainBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IsolatedFileKeychainBackend")
            .field("mode", &"isolated-file-backend-d0-dummy-only")
            .field("root_dir", &self.root_dir)
            .field("pinned_dir_identity", &self.pinned_dir.identity())
            .finish()
    }
}

impl IsolatedFileKeychainBackend {
    /// 校验、创建并固定 `<root>/keychain/` 目录身份，构造受控隔离文件凭据后端（仅用于 D0 验收假凭据）：
    /// 拒绝空路径、相对路径、`..`、符号链接/重解析点、正式应用数据目录及任何 Git 仓库/管理目录内部路径。
    pub fn new(root_dir: impl AsRef<Path>) -> Result<Self, AppError> {
        let raw_dir = root_dir.as_ref();
        if raw_dir.as_os_str().is_empty() {
            return Err(AppError::invalid_input("隔离凭据存储目录路径不能为空"));
        }
        if !raw_dir.is_absolute() {
            return Err(AppError::invalid_input(format!(
                "隔离凭据存储目录必须为绝对路径: '{}'",
                raw_dir.display()
            )));
        }
        for comp in raw_dir.components() {
            if matches!(comp, std::path::Component::ParentDir) {
                return Err(AppError::invalid_input(format!(
                    "隔离凭据存储目录不允许包含上级目录穿越段 '..': '{}'",
                    raw_dir.display()
                )));
            }
        }

        // 消除末尾分隔符后再执行非跟随校验、正式目录排斥与 Git 边界校验（绝不吞没重解析点探测错误）
        let normalized_dir = crate::desktop::normalize_lexical_path_for_nofollow(raw_dir);
        Self::validate_dir_entry_nofollow(&normalized_dir, false)?;
        let _pre =
            crate::desktop::validate_isolated_dir_git_boundary(&normalized_dir, "凭据存储目录")?;

        fs::create_dir_all(&normalized_dir).map_err(|err| {
            AppError::io_error(format!(
                "创建隔离凭据存储目录 '{}' 失败: {err}",
                normalized_dir.display()
            ))
        })?;
        Self::validate_dir_entry_nofollow(&normalized_dir, true)?;

        let canonical = fs::canonicalize(&normalized_dir).map_err(|err| {
            AppError::io_error(format!(
                "规范化隔离凭据存储目录 '{}' 失败: {err}",
                normalized_dir.display()
            ))
        })?;
        Self::validate_dir_entry_nofollow(&canonical, true)?;
        let canonical =
            crate::desktop::validate_isolated_dir_git_boundary(&canonical, "凭据存储目录")?;

        // 强制私有目录权限（POSIX 0o700）
        platform::set_private_dir_permissions(&canonical).map_err(|err| {
            AppError::io_error(format!(
                "设置隔离凭据存储目录 '{}' 私有权限失败: {err}",
                canonical.display()
            ))
        })?;

        // 打开并钉住内核目录句柄，贯穿后续全部读写删除生命周期
        let pinned_dir = platform::open_pinned_directory_nofollow(&canonical).map_err(|err| {
            AppError::io_error(format!(
                "固定隔离凭据存储目录 '{}' 句柄与身份失败: {err}",
                canonical.display()
            ))
        })?;

        Ok(Self {
            root_dir: canonical,
            pinned_dir,
            io_lock: Mutex::new(()),
        })
    }

    /// 返回当前隔离文件凭据后端绑定的规范化存储根目录
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// 返回初始化时固定的 `<root>/keychain` 目录节点身份
    pub fn pinned_dir_identity(&self) -> platform::FileIdentity {
        self.pinned_dir.identity()
    }

    /// 校验目录节点非符号链接/重解析点且为常规目录（所有重解析点探测错误均严格向上传播）
    fn validate_dir_entry_nofollow(dir: &Path, must_exist: bool) -> Result<(), AppError> {
        let meta = match fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound && !must_exist => return Ok(()),
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "检查隔离凭据存储目录 '{}' 失败: {err}",
                    dir.display()
                )));
            }
        };
        let is_reparse = platform::is_symlink_or_reparse_point(dir).map_err(|err| {
            AppError::io_error(format!(
                "检测隔离凭据存储目录 '{}' 重解析点状态失败: {err}",
                dir.display()
            ))
        })?;
        if meta.file_type().is_symlink() || is_reparse {
            return Err(AppError::invalid_input(format!(
                "拒绝将符号链接或重解析点用作隔离凭据存储目录: '{}'",
                dir.display()
            )));
        }
        if !meta.is_dir() {
            return Err(AppError::invalid_input(format!(
                "隔离凭据存储目录必须为常规目录: '{}'",
                dir.display()
            )));
        }
        Ok(())
    }

    /// 实时复核 `<root>/keychain` 路径仍指向初始化时钉住的同一物理目录身份，目录被替换、移走或变为链接时立即拒绝
    fn verify_pinned_directory_live(&self) -> Result<(), KeychainBackendError> {
        let is_reparse = platform::is_symlink_or_reparse_point(&self.root_dir)
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        if is_reparse {
            return Err(KeychainBackendError::Io(String::new()));
        }
        let live_id = platform::symlink_file_identity(&self.root_dir)
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        if live_id != self.pinned_dir.identity() {
            return Err(KeychainBackendError::Io(String::new()));
        }
        Ok(())
    }

    /// 校验凭据键名并将 `(service, account)` 经长度前缀域分离 SHA-256 映射为无碰撞安全文件名
    fn secret_file_name(
        &self,
        service: &str,
        account: &str,
    ) -> Result<String, KeychainBackendError> {
        let svc = service.trim();
        let acct = account.trim();
        if svc.is_empty()
            || acct.is_empty()
            || svc.len() > MAX_ACCOUNT_NAME_BYTES
            || acct.len() > MAX_ACCOUNT_NAME_BYTES
            || svc.chars().any(char::is_control)
            || acct.chars().any(char::is_control)
        {
            return Err(KeychainBackendError::Io(String::new()));
        }

        let mut hasher = crate::git::reader::Sha256::new();
        hasher.update(b"turret-isolated-keychain-v1\0");
        hasher.update(svc.len().to_string().as_bytes());
        hasher.update(b":");
        hasher.update(svc.as_bytes());
        hasher.update(b"\0");
        hasher.update(acct.len().to_string().as_bytes());
        hasher.update(b":");
        hasher.update(acct.as_bytes());
        Ok(format!("{}.secret", hasher.finalize_hex()))
    }
}

impl KeychainBackend for IsolatedFileKeychainBackend {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        if validate_secret_value(secret).is_err() {
            return Err(KeychainBackendError::Io(String::new()));
        }
        let file_name = self.secret_file_name(service, account)?;
        let target_path = self.root_dir.join(&file_name);
        let _io_guard = lock_unpoisoned(&self.io_lock);

        // 1. 写入前复核钉住目录身份未漂移，并经钉住目录非跟随核验目标文件不为链接/非常规/多硬链接
        self.verify_pinned_directory_live()?;
        match self
            .pinned_dir
            .inspect_child_entry_nofollow(&file_name)
            .map_err(|_| KeychainBackendError::Io(String::new()))?
        {
            None => {}
            Some(platform::PinnedChildEntryInfo::RegularFile(info)) if info.nlink == 1 => {}
            _ => return Err(KeychainBackendError::Io(String::new())),
        }

        let seq = NEXT_ISOLATED_KC_TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let pid = std::process::id();
        let nonce = uuid::Uuid::new_v4().simple();
        let tmp_path = self.root_dir.join(format!(".kc.{pid}.{seq}.{nonce}.tmp"));

        // 2. 以私有权限（POSIX 0o600）独占新建临时文件，避免默认 umask 留宽权限窗口
        let mut file = platform::create_private_file_new(&tmp_path)
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        let mut tmp_guard = OwnedIsolatedKeychainTempGuard {
            path: tmp_path.clone(),
            armed: true,
        };

        file.write_all(secret.as_bytes())
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        file.flush()
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        file.sync_all()
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        drop(file);

        platform::set_private_file_permissions(&tmp_path)
            .map_err(|_| KeychainBackendError::Io(String::new()))?;

        // 3. 原子替换前后再次锚定钉住目录身份与目标条目类型，严防目录或目标文件替换逃逸
        self.verify_pinned_directory_live()?;
        platform::atomic_replace_pinned_regular_file(&self.pinned_dir, &tmp_path, &target_path)
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        tmp_guard.disarm();
        self.verify_pinned_directory_live()?;
        Ok(())
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        let file_name = self.secret_file_name(service, account)?;
        let _io_guard = lock_unpoisoned(&self.io_lock);

        self.verify_pinned_directory_live()?;
        let opened = self
            .pinned_dir
            .open_child_regular_file_nofollow(&file_name, false)
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        let Some((info, mut file)) = opened else {
            self.verify_pinned_directory_live()?;
            return Err(KeychainBackendError::NotFound);
        };
        if info.nlink != 1 {
            return Err(KeychainBackendError::Io(String::new()));
        }

        let mut raw = Vec::new();
        if file.read_to_end(&mut raw).is_err() {
            zeroize_bytes(&mut raw);
            return Err(KeychainBackendError::Io(String::new()));
        }
        drop(file);

        if self.verify_pinned_directory_live().is_err() {
            zeroize_bytes(&mut raw);
            return Err(KeychainBackendError::Io(String::new()));
        }
        decode_native_secret_bytes(raw)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        let file_name = self.secret_file_name(service, account)?;
        let _io_guard = lock_unpoisoned(&self.io_lock);

        self.verify_pinned_directory_live()?;
        let opened = self
            .pinned_dir
            .open_child_regular_file_nofollow(&file_name, false)
            .map_err(|_| KeychainBackendError::Io(String::new()))?;
        let Some((info, mut file)) = opened else {
            self.verify_pinned_directory_live()?;
            return Err(KeychainBackendError::NotFound);
        };
        if info.nlink != 1 {
            return Err(KeychainBackendError::Io(String::new()));
        }

        let mut raw = Vec::new();
        let read_res = file.read_to_end(&mut raw);
        drop(file);
        if read_res.is_err() {
            zeroize_bytes(&mut raw);
            return Err(KeychainBackendError::Io(String::new()));
        }
        let expected_len = raw.len() as u64;
        let mut hasher = crate::git::reader::Sha256::new();
        hasher.update(&raw);
        let expected_hex = hasher.finalize_hex();
        zeroize_bytes(&mut raw);

        // 锚定在固定目录句柄上执行受约束非跟随原子删除，目录身份或文件对象漂移时立即拒绝且绝不误删外部文件
        self.verify_pinned_directory_live()?;
        self.pinned_dir
            .unlink_verified_child_entry_nofollow(
                std::ffi::OsStr::new(&file_name),
                info.identity,
                false,
                1,
                expected_len,
                move |stream| {
                    let mut verify_buf = Vec::new();
                    if stream.read_to_end(&mut verify_buf).is_err() {
                        zeroize_bytes(&mut verify_buf);
                        return Ok(false);
                    }
                    let mut h = crate::git::reader::Sha256::new();
                    h.update(&verify_buf);
                    let actual_hex = h.finalize_hex();
                    zeroize_bytes(&mut verify_buf);
                    Ok(actual_hex == expected_hex)
                },
                |_| false,
            )
            .map_err(|err| {
                if err.kind() == ErrorKind::NotFound {
                    KeychainBackendError::NotFound
                } else {
                    KeychainBackendError::Io(String::new())
                }
            })?;
        self.verify_pinned_directory_live()?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "isolated_backend_tests.rs"]
mod tests;
