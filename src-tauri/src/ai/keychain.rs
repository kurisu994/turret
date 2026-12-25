//! 系统凭据（macOS Keychain / Windows Credential Manager 原生 FFI）封装与短期内存缓存模块

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{compiler_fence, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::ai::client::{
    normalize_endpoint_fingerprint, normalize_endpoint_fingerprint_with_options,
};
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::{self, NativeKeychainError};

mod backend;
mod cache;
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
pub use manager::KeychainManager;
use metadata::atomic_write_metadata_file;
use metadata::lock_unpoisoned;
use metadata::read_metadata_file;
use metadata::sanitize_service_metadata_entries;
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
pub struct OsKeychainBackend;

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
        Self
    }

    /// 返回当前运行时操作系统标识
    pub fn target_os(&self) -> &'static str {
        std::env::consts::OS
    }
}

impl KeychainBackend for OsKeychainBackend {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        platform::os_keychain_set_secret(service, account, secret.as_bytes())
            .map_err(map_native_keychain_error)
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        let raw = platform::os_keychain_get_secret(service, account)
            .map_err(map_native_keychain_error)?;
        decode_native_secret_bytes(raw)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        platform::os_keychain_delete_secret(service, account).map_err(map_native_keychain_error)
    }
}

#[cfg(test)]
mod tests;
