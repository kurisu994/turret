//! Windows 凭据管理器 advapi32 FFI 与进程内密钥存取删

use super::ffi::{WinFileTime, ERROR_ACCESS_DENIED};

#[allow(dead_code)]
const CRED_TYPE_GENERIC: u32 = 1;
#[allow(dead_code)]
const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
#[allow(dead_code)]
const ERROR_NOT_FOUND_WIN32: i32 = 1168;
#[allow(dead_code)]
const ERROR_NO_SUCH_LOGON_SESSION: i32 = 1312;
#[allow(dead_code)]
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
#[allow(dead_code)]
const ERROR_NOT_SUPPORTED_WIN32: i32 = 50;
#[allow(dead_code)]
const RPC_S_SERVER_UNAVAILABLE: i32 = 1722;
#[allow(dead_code)]
const ERROR_INVALID_PARAMETER_WIN32: i32 = 87;

#[repr(C)]
#[allow(dead_code)]
struct CredentialW {
    flags: u32,
    cred_type: u32,
    target_name: *mut u16,
    comment: *mut u16,
    last_written: WinFileTime,
    credential_blob_size: u32,
    credential_blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *mut std::ffi::c_void,
    target_alias: *mut u16,
    user_name: *mut u16,
}

#[allow(dead_code)]
#[link(name = "advapi32")]
extern "system" {
    fn CredWriteW(credential: *mut CredentialW, flags: u32) -> i32;
    fn CredReadW(
        target_name: *const u16,
        cred_type: u32,
        flags: u32,
        credential: *mut *mut CredentialW,
    ) -> i32;
    fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> i32;
    fn CredFree(buffer: *mut std::ffi::c_void);
}

#[allow(dead_code)]
struct WinCredGuard(*mut CredentialW);

impl Drop for WinCredGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 指针由 Win32 CredReadW 分配且仅在此释放一次
            unsafe {
                CredFree(self.0.cast::<std::ffi::c_void>());
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

#[allow(dead_code)]
struct ZeroizeVecGuard(Vec<u8>);

impl Drop for ZeroizeVecGuard {
    fn drop(&mut self) {
        for byte in self.0.iter_mut() {
            // SAFETY: byte 来自有效可变引用，write_volatile 防止编译器擦除优化
            unsafe {
                std::ptr::write_volatile(std::ptr::from_mut(byte), 0u8);
            }
        }
        for slot in self.0.spare_capacity_mut() {
            // SAFETY: slot 指向已分配容量内的有效槽位
            unsafe {
                std::ptr::write_volatile(slot.as_mut_ptr(), 0u8);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        self.0.clear();
    }
}

#[allow(dead_code)]
fn map_win32_cred_error(code: i32) -> super::super::NativeKeychainError {
    match code {
        ERROR_NOT_FOUND_WIN32 => super::super::NativeKeychainError::NotFound,
        ERROR_ACCESS_DENIED | ERROR_NO_SUCH_LOGON_SESSION | ERROR_PRIVILEGE_NOT_HELD => {
            super::super::NativeKeychainError::AccessDenied(code)
        }
        ERROR_NOT_SUPPORTED_WIN32 | RPC_S_SERVER_UNAVAILABLE => {
            super::super::NativeKeychainError::Unavailable(code)
        }
        other => super::super::NativeKeychainError::Io(other),
    }
}

#[allow(dead_code)]
fn last_win32_cred_error() -> super::super::NativeKeychainError {
    let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
    map_win32_cred_error(code)
}

#[allow(dead_code)]
fn encode_utf16_nul(raw: &str) -> Result<Vec<u16>, super::super::NativeKeychainError> {
    if raw.contains('\0') {
        return Err(super::super::NativeKeychainError::Io(
            ERROR_INVALID_PARAMETER_WIN32,
        ));
    }
    let mut wide: Vec<u16> = raw.encode_utf16().collect();
    wide.push(0);
    Ok(wide)
}

#[allow(dead_code)]
fn build_windows_cred_target(
    service: &str,
    account: &str,
) -> Result<Vec<u16>, super::super::NativeKeychainError> {
    let target = format!("{service}:{account}");
    encode_utf16_nul(&target)
}

#[allow(dead_code)]
pub(crate) fn keychain_set_secret(
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), super::super::NativeKeychainError> {
    let mut target_wide = build_windows_cred_target(service, account)?;
    let mut user_wide = encode_utf16_nul(account)?;
    let blob_size = u32::try_from(secret.len())
        .map_err(|_| super::super::NativeKeychainError::Io(ERROR_INVALID_PARAMETER_WIN32))?;
    let mut blob_guard = ZeroizeVecGuard(secret.to_vec());
    let blob_ptr = if blob_size == 0 {
        std::ptr::null_mut()
    } else {
        blob_guard.0.as_mut_ptr()
    };
    let mut cred = CredentialW {
        flags: 0,
        cred_type: CRED_TYPE_GENERIC,
        target_name: target_wide.as_mut_ptr(),
        comment: std::ptr::null_mut(),
        last_written: WinFileTime::default(),
        credential_blob_size: blob_size,
        credential_blob: blob_ptr,
        persist: CRED_PERSIST_LOCAL_MACHINE,
        attribute_count: 0,
        attributes: std::ptr::null_mut(),
        target_alias: std::ptr::null_mut(),
        user_name: user_wide.as_mut_ptr(),
    };
    // SAFETY: target_wide / user_wide 以 NUL 结尾，blob_guard 在 CredWriteW 返回后才 Drop 擦除
    let ok = unsafe { CredWriteW(&mut cred, 0) };
    let result = if ok != 0 {
        Ok(())
    } else {
        Err(last_win32_cred_error())
    };
    drop(blob_guard);
    result
}

#[allow(dead_code)]
pub(crate) fn keychain_get_secret(
    service: &str,
    account: &str,
) -> Result<Vec<u8>, super::super::NativeKeychainError> {
    let target_wide = build_windows_cred_target(service, account)?;
    let mut cred_ptr: *mut CredentialW = std::ptr::null_mut();
    // SAFETY: target_wide 为 NUL 结尾 UTF-16 串，输出指针由 WinCredGuard 保证释放
    let ok = unsafe { CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
    if ok == 0 {
        let err = last_win32_cred_error();
        let _guard = WinCredGuard(cred_ptr);
        return Err(err);
    }
    let guard = WinCredGuard(cred_ptr);
    if guard.0.is_null() {
        return Err(super::super::NativeKeychainError::Io(
            ERROR_INVALID_PARAMETER_WIN32,
        ));
    }
    // SAFETY: CredReadW 成功返回非空 CREDENTIALW 指针，受 guard 生命周期保护
    let cred = unsafe { &*guard.0 };
    let len = usize::try_from(cred.credential_blob_size)
        .map_err(|_| super::super::NativeKeychainError::Io(ERROR_INVALID_PARAMETER_WIN32))?;
    if len == 0 {
        return Ok(Vec::new());
    }
    if cred.credential_blob.is_null() {
        return Err(super::super::NativeKeychainError::Io(
            ERROR_INVALID_PARAMETER_WIN32,
        ));
    }
    // SAFETY: credential_blob 非空且长度由 Win32 CredReadW 保证有效
    let bytes = unsafe { std::slice::from_raw_parts(cred.credential_blob, len).to_vec() };
    Ok(bytes)
}

#[allow(dead_code)]
pub(crate) fn keychain_delete_secret(
    service: &str,
    account: &str,
) -> Result<(), super::super::NativeKeychainError> {
    let target_wide = build_windows_cred_target(service, account)?;
    // SAFETY: target_wide 为有效 NUL 结尾 UTF-16 串
    let ok = unsafe { CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok != 0 {
        Ok(())
    } else {
        Err(last_win32_cred_error())
    }
}
