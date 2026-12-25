//! 系统凭据（macOS Keychain / Windows Credential Manager 原生 FFI）封装与短期内存缓存模块

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{compiler_fence, AtomicU64, AtomicUsize, Ordering};
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::ai::client::{
    normalize_endpoint_fingerprint, normalize_endpoint_fingerprint_with_options,
};
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::{self, NativeKeychainError};

mod backend;
mod cache;
mod isolated_backend;
mod manager;
mod metadata;
mod secret;
mod secret_ops;

use backend::decode_native_secret_bytes;
pub use backend::map_keychain_error;
use backend::map_native_keychain_error;
use backend::redact_backend_error_to_controlled;
pub use backend::KeychainBackend;
pub use backend::KeychainBackendError;
use cache::cleared_during_read_error;
use cache::compute_cache_expiry;
use cache::keychain_missing_on_generation_error;
use cache::stale_concurrent_read_error;
use cache::CachedSecret;
use cache::InFlightLeaderGuard;
use cache::InFlightOutcome;
use cache::InFlightSlot;
use cache::KeychainManagerState;
pub use isolated_backend::IsolatedFileKeychainBackend;
pub use manager::KeychainManager;
use metadata::atomic_write_metadata_file;
use metadata::lock_unpoisoned;
use metadata::read_metadata_file;
use metadata::read_unpoisoned;
use metadata::sanitize_service_metadata_entries;
use metadata::write_unpoisoned;
use metadata::zeroize_bytes;
#[cfg(test)]
use metadata::zeroize_slice;
use metadata::ReadMetadataFileOutcome;
pub use metadata::SecretAccountMetadata;
use metadata::SecretMetadataFile;
pub use metadata::DEFAULT_SECRET_CACHE_TTL;
pub use metadata::KEYCHAIN_METADATA_FILE_NAME;
use metadata::KEYCHAIN_METADATA_SCHEMA_VERSION;
pub use metadata::KEYCHAIN_SERVICE;
pub use metadata::MAX_ACCOUNT_NAME_BYTES;
use metadata::MAX_READ_EPOCH_RETRIES;
use secret::extract_safe_status_code;
pub use secret::normalize_account_name;
#[cfg(test)]
use secret::normalize_service_name;
pub use secret::sanitize_keychain_diagnostic;
use secret::validate_secret_value;
pub use secret::SecretString;

/// 生产默认跨平台系统凭据后端（进程内原生 OS FFI，零子进程、零命令行参数与环境变量明文传递）
#[derive(Clone, Default)]
pub struct OsKeychainBackend {
    /// 仅单测使用：允许无全局环境变量竞争地直接覆盖 `TURRET_ISOLATED_DATA_DIR` 观测值，验证真实 trait 方法拦截
    #[cfg(test)]
    isolated_env_override: Option<Option<std::ffi::OsString>>,
}

impl fmt::Debug for OsKeychainBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsKeychainBackend")
            .field("mode", &"in-process-native-ffi")
            .field("target_os", &std::env::consts::OS)
            .finish()
    }
}

impl OsKeychainBackend {
    /// 构造默认进程内原生系统凭据后端
    pub fn new() -> Self {
        Self {
            #[cfg(test)]
            isolated_env_override: None,
        }
    }

    /// 测试专用：构造带受控 `TURRET_ISOLATED_DATA_DIR` 观测值的 `OsKeychainBackend`，直接覆盖 `set_secret`/`get_secret`/`delete_secret` 真实方法护栏
    #[cfg(test)]
    pub(crate) fn with_isolated_env_override_for_test(
        isolated_env: Option<std::ffi::OsString>,
    ) -> Self {
        Self {
            isolated_env_override: Some(isolated_env),
        }
    }

    fn effective_isolated_env(&self) -> Option<std::ffi::OsString> {
        #[cfg(test)]
        if let Some(ref overridden) = self.isolated_env_override {
            return overridden.clone();
        }
        std::env::var_os(crate::TURRET_ISOLATED_DATA_DIR_ENV)
    }

    /// 返回当前运行时操作系统标识
    pub fn target_os(&self) -> &'static str {
        std::env::consts::OS
    }

    /// 校验指定隔离环境变量值是否禁止调用原生系统钥匙串（双保险 fail-closed，供生产与无全局竞争单测共用）
    pub fn guard_os_keychain_access_with_env(
        isolated_env: Option<&std::ffi::OsStr>,
    ) -> Result<(), KeychainBackendError> {
        if isolated_env.is_some() {
            return Err(KeychainBackendError::Unavailable(
                "isolated_mode_os_keychain_blocked".to_string(),
            ));
        }
        Ok(())
    }

    /// 双保险护栏执行器：若隔离环境变量已设置则直接 fail-closed 返回 `Unavailable`，短路且绝不执行底层原生钥匙串闭包
    pub(crate) fn run_with_isolation_guard<T, F>(
        isolated_env: Option<&std::ffi::OsStr>,
        native_op: F,
    ) -> Result<T, KeychainBackendError>
    where
        F: FnOnce() -> Result<T, KeychainBackendError>,
    {
        Self::guard_os_keychain_access_with_env(isolated_env)?;
        native_op()
    }
}

impl KeychainBackend for OsKeychainBackend {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        let raw_env = self.effective_isolated_env();
        Self::run_with_isolation_guard(raw_env.as_deref(), || {
            platform::os_keychain_set_secret(service, account, secret.as_bytes())
                .map_err(map_native_keychain_error)
        })
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        let raw_env = self.effective_isolated_env();
        Self::run_with_isolation_guard(raw_env.as_deref(), || {
            let raw = platform::os_keychain_get_secret(service, account)
                .map_err(map_native_keychain_error)?;
            decode_native_secret_bytes(raw)
        })
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        let raw_env = self.effective_isolated_env();
        Self::run_with_isolation_guard(raw_env.as_deref(), || {
            platform::os_keychain_delete_secret(service, account).map_err(map_native_keychain_error)
        })
    }
}

#[cfg(test)]
mod tests;
