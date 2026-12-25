//! Linux 原生凭据库占位适配入口（未接入时返回受控 Unavailable）

#[allow(dead_code)]
pub(crate) fn keychain_set_secret(
    _service: &str,
    _account: &str,
    _secret: &[u8],
) -> Result<(), super::super::NativeKeychainError> {
    Err(super::super::NativeKeychainError::Unavailable(-1))
}

#[allow(dead_code)]
pub(crate) fn keychain_get_secret(
    _service: &str,
    _account: &str,
) -> Result<Vec<u8>, super::super::NativeKeychainError> {
    Err(super::super::NativeKeychainError::Unavailable(-1))
}

#[allow(dead_code)]
pub(crate) fn keychain_delete_secret(
    _service: &str,
    _account: &str,
) -> Result<(), super::super::NativeKeychainError> {
    Err(super::super::NativeKeychainError::Unavailable(-1))
}
