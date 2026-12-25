//! macOS Security/CoreFoundation 框架原生进程内钥匙串存取删

#[allow(dead_code)]
const ERR_SEC_SUCCESS: i32 = 0;
#[allow(dead_code)]
const ERR_SEC_UNIMPLEMENTED: i32 = -4;
#[allow(dead_code)]
const ERR_SEC_PARAM: i32 = -50;
#[allow(dead_code)]
const ERR_SEC_WR_PERM: i32 = -61;
#[allow(dead_code)]
const ERR_SEC_USER_CANCELED: i32 = -128;
#[allow(dead_code)]
const ERR_SEC_NOT_AVAILABLE: i32 = -25291;
#[allow(dead_code)]
const ERR_SEC_READ_ONLY: i32 = -25292;
#[allow(dead_code)]
const ERR_SEC_AUTH_FAILED: i32 = -25293;
#[allow(dead_code)]
const ERR_SEC_NO_SUCH_KEYCHAIN: i32 = -25294;
#[allow(dead_code)]
const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
#[allow(dead_code)]
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
#[allow(dead_code)]
const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
#[allow(dead_code)]
const ERR_SEC_MISSING_ENTITLEMENT: i32 = -34018;

#[allow(dead_code)]
#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecKeychainFindGenericPassword(
        keychain_or_array: *const std::ffi::c_void,
        service_name_length: u32,
        service_name: *const std::ffi::c_char,
        account_name_length: u32,
        account_name: *const std::ffi::c_char,
        password_length: *mut u32,
        password_data: *mut *mut std::ffi::c_void,
        item_ref: *mut *mut std::ffi::c_void,
    ) -> i32;

    fn SecKeychainAddGenericPassword(
        keychain: *mut std::ffi::c_void,
        service_name_length: u32,
        service_name: *const std::ffi::c_char,
        account_name_length: u32,
        account_name: *const std::ffi::c_char,
        password_length: u32,
        password_data: *const std::ffi::c_void,
        item_ref: *mut *mut std::ffi::c_void,
    ) -> i32;

    fn SecKeychainItemModifyAttributesAndData(
        item_ref: *mut std::ffi::c_void,
        attr_list: *const std::ffi::c_void,
        length: u32,
        data: *const std::ffi::c_void,
    ) -> i32;

    fn SecKeychainItemDelete(item_ref: *mut std::ffi::c_void) -> i32;

    fn SecKeychainItemFreeContent(
        attr_list: *mut std::ffi::c_void,
        data: *mut std::ffi::c_void,
    ) -> i32;
}

#[allow(dead_code)]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const std::ffi::c_void);
}

#[allow(dead_code)]
struct SecItemRefGuard(*mut std::ffi::c_void);

impl Drop for SecItemRefGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: item_ref 由 Security.framework 持有引用返回且仅在此释放一次
            unsafe {
                CFRelease(self.0.cast_const());
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

#[allow(dead_code)]
struct SecContentGuard(*mut std::ffi::c_void);

impl Drop for SecContentGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: data 指针由 SecKeychainFindGenericPassword 分配且仅在此释放一次
            unsafe {
                let _ = SecKeychainItemFreeContent(std::ptr::null_mut(), self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

#[allow(dead_code)]
fn map_macos_sec_status(status: i32) -> super::super::NativeKeychainError {
    match status {
        ERR_SEC_ITEM_NOT_FOUND => super::super::NativeKeychainError::NotFound,
        ERR_SEC_USER_CANCELED
        | ERR_SEC_AUTH_FAILED
        | ERR_SEC_INTERACTION_NOT_ALLOWED
        | ERR_SEC_READ_ONLY
        | ERR_SEC_WR_PERM
        | ERR_SEC_MISSING_ENTITLEMENT => super::super::NativeKeychainError::AccessDenied(status),
        ERR_SEC_NOT_AVAILABLE | ERR_SEC_NO_SUCH_KEYCHAIN | ERR_SEC_UNIMPLEMENTED => {
            super::super::NativeKeychainError::Unavailable(status)
        }
        other => super::super::NativeKeychainError::Io(other),
    }
}

#[allow(dead_code)]
pub(crate) fn keychain_set_secret(
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), super::super::NativeKeychainError> {
    let service_len = u32::try_from(service.len())
        .map_err(|_| super::super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
    let account_len = u32::try_from(account.len())
        .map_err(|_| super::super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
    let secret_len = u32::try_from(secret.len())
        .map_err(|_| super::super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
    let secret_ptr = if secret.is_empty() {
        std::ptr::null()
    } else {
        secret.as_ptr().cast::<std::ffi::c_void>()
    };

    // SAFETY: 传入长度与有效切片指针精确匹配，Security.framework 仅同步只读访问输入缓冲
    let add_status = unsafe {
        SecKeychainAddGenericPassword(
            std::ptr::null_mut(),
            service_len,
            service.as_ptr().cast::<std::ffi::c_char>(),
            account_len,
            account.as_ptr().cast::<std::ffi::c_char>(),
            secret_len,
            secret_ptr,
            std::ptr::null_mut(),
        )
    };
    if add_status == ERR_SEC_SUCCESS {
        return Ok(());
    }
    if add_status != ERR_SEC_DUPLICATE_ITEM {
        return Err(map_macos_sec_status(add_status));
    }

    let mut raw_item: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: 仅请求 item_ref 以执行原地更新，password_length 与 password_data 传空指针
    let find_status = unsafe {
        SecKeychainFindGenericPassword(
            std::ptr::null(),
            service_len,
            service.as_ptr().cast::<std::ffi::c_char>(),
            account_len,
            account.as_ptr().cast::<std::ffi::c_char>(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut raw_item,
        )
    };
    let item_guard = SecItemRefGuard(raw_item);
    if find_status != ERR_SEC_SUCCESS {
        return Err(map_macos_sec_status(find_status));
    }
    if item_guard.0.is_null() {
        return Err(super::super::NativeKeychainError::Io(
            ERR_SEC_ITEM_NOT_FOUND,
        ));
    }
    // SAFETY: item_guard.0 非空有效，secret_ptr 与 secret_len 对应调用期间有效只读切片
    let modify_status = unsafe {
        SecKeychainItemModifyAttributesAndData(
            item_guard.0,
            std::ptr::null(),
            secret_len,
            secret_ptr,
        )
    };
    if modify_status == ERR_SEC_SUCCESS {
        Ok(())
    } else {
        Err(map_macos_sec_status(modify_status))
    }
}

#[allow(dead_code)]
pub(crate) fn keychain_get_secret(
    service: &str,
    account: &str,
) -> Result<Vec<u8>, super::super::NativeKeychainError> {
    let service_len = u32::try_from(service.len())
        .map_err(|_| super::super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
    let account_len = u32::try_from(account.len())
        .map_err(|_| super::super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
    let mut password_len: u32 = 0;
    let mut password_data: *mut std::ffi::c_void = std::ptr::null_mut();

    // SAFETY: 传入有效长度与输出指针，password_data 由 SecContentGuard 确保释放
    let status = unsafe {
        SecKeychainFindGenericPassword(
            std::ptr::null(),
            service_len,
            service.as_ptr().cast::<std::ffi::c_char>(),
            account_len,
            account.as_ptr().cast::<std::ffi::c_char>(),
            &mut password_len,
            &mut password_data,
            std::ptr::null_mut(),
        )
    };
    let content_guard = SecContentGuard(password_data);
    if status != ERR_SEC_SUCCESS {
        return Err(map_macos_sec_status(status));
    }
    let len = usize::try_from(password_len)
        .map_err(|_| super::super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
    if len == 0 {
        return Ok(Vec::new());
    }
    if content_guard.0.is_null() {
        return Err(super::super::NativeKeychainError::Io(ERR_SEC_PARAM));
    }
    // SAFETY: status == ERR_SEC_SUCCESS 且 len > 0、指针非空，受 content_guard 生命周期保护
    let bytes = unsafe { std::slice::from_raw_parts(content_guard.0.cast::<u8>(), len).to_vec() };
    Ok(bytes)
}

#[allow(dead_code)]
pub(crate) fn keychain_delete_secret(
    service: &str,
    account: &str,
) -> Result<(), super::super::NativeKeychainError> {
    let service_len = u32::try_from(service.len())
        .map_err(|_| super::super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
    let account_len = u32::try_from(account.len())
        .map_err(|_| super::super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
    let mut raw_item: *mut std::ffi::c_void = std::ptr::null_mut();

    // SAFETY: 仅获取 item_ref 用于删除，返回后由 SecItemRefGuard 调用 CFRelease 释放
    let find_status = unsafe {
        SecKeychainFindGenericPassword(
            std::ptr::null(),
            service_len,
            service.as_ptr().cast::<std::ffi::c_char>(),
            account_len,
            account.as_ptr().cast::<std::ffi::c_char>(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut raw_item,
        )
    };
    let item_guard = SecItemRefGuard(raw_item);
    if find_status != ERR_SEC_SUCCESS {
        return Err(map_macos_sec_status(find_status));
    }
    if item_guard.0.is_null() {
        return Err(super::super::NativeKeychainError::NotFound);
    }
    // SAFETY: item_guard.0 非空有效，删除后仍由 SecItemRefGuard 执行 CFRelease
    let del_status = unsafe { SecKeychainItemDelete(item_guard.0) };
    if del_status == ERR_SEC_SUCCESS {
        Ok(())
    } else {
        Err(map_macos_sec_status(del_status))
    }
}
