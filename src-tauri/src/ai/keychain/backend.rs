use super::*;

/// 系统凭据后端错误分类（手动实现 `Debug` / `Display`，绝不泄露任何原始详情文本）
#[derive(Clone, PartialEq, Eq)]
pub enum KeychainBackendError {
    /// 系统钥匙串拒绝访问、未解锁或用户取消授权
    AccessDenied(String),
    /// 目标服务与账号对应的凭据条目不存在
    NotFound,
    /// 当前操作系统不支持或系统凭据服务不可用
    Unavailable(String),
    /// 进程内原生系统凭据调用或解码失败
    Io(String),
}

impl KeychainBackendError {
    /// 返回受控错误分类标识
    pub fn category(&self) -> &'static str {
        match self {
            Self::AccessDenied(_) => "AccessDenied",
            Self::NotFound => "NotFound",
            Self::Unavailable(_) => "Unavailable",
            Self::Io(_) => "Io",
        }
    }

    /// 若内部详情为受控安全数字状态码（`os_status=<i32>`），返回该状态码
    pub fn safe_status_code(&self) -> Option<i32> {
        match self {
            Self::AccessDenied(detail) | Self::Unavailable(detail) | Self::Io(detail) => {
                extract_safe_status_code(detail)
            }
            Self::NotFound => None,
        }
    }
}

impl fmt::Debug for KeychainBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ds = f.debug_struct("KeychainBackendError");
        ds.field("category", &self.category());
        if let Some(code) = self.safe_status_code() {
            ds.field("status_code", &code);
        }
        ds.finish()
    }
}

impl fmt::Display for KeychainBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self, self.safe_status_code()) {
            (Self::AccessDenied(_), Some(code)) => {
                write!(
                    f,
                    "系统钥匙串拒绝访问（category=AccessDenied, status={code}）"
                )
            }
            (Self::AccessDenied(_), None) => {
                f.write_str("系统钥匙串拒绝访问（category=AccessDenied）")
            }
            (Self::NotFound, _) => f.write_str("系统钥匙串中未找到对应凭据（category=NotFound）"),
            (Self::Unavailable(_), Some(code)) => {
                write!(
                    f,
                    "系统钥匙串服务不可用（category=Unavailable, status={code}）"
                )
            }
            (Self::Unavailable(_), None) => {
                f.write_str("系统钥匙串服务不可用（category=Unavailable）")
            }
            (Self::Io(_), Some(code)) => {
                write!(f, "系统钥匙串读写失败（category=Io, status={code}）")
            }
            (Self::Io(_), None) => f.write_str("系统钥匙串读写失败（category=Io）"),
        }
    }
}

impl std::error::Error for KeychainBackendError {}

pub(super) fn redact_backend_error_to_controlled(
    err: KeychainBackendError,
) -> KeychainBackendError {
    let controlled = err
        .safe_status_code()
        .map(|code| format!("os_status={code}"))
        .unwrap_or_default();
    match err {
        KeychainBackendError::AccessDenied(_) => KeychainBackendError::AccessDenied(controlled),
        KeychainBackendError::NotFound => KeychainBackendError::NotFound,
        KeychainBackendError::Unavailable(_) => KeychainBackendError::Unavailable(controlled),
        KeychainBackendError::Io(_) => KeychainBackendError::Io(controlled),
    }
}

fn format_controlled_tag(category: &str, status_code: Option<i32>) -> String {
    match status_code {
        Some(code) => format!("category={category}, status={code}"),
        None => format!("category={category}"),
    }
}

/// 将系统凭据后端错误映射为统一 `AppError`（仅向上返回受控错误分类与安全数字状态码，绝不透传系统诊断原文）
pub fn map_keychain_error(err: KeychainBackendError, context: &str) -> AppError {
    let status_code = err.safe_status_code();
    match err {
        KeychainBackendError::AccessDenied(_) => {
            let tag = format_controlled_tag("AccessDenied", status_code);
            let message = format!("{context}：系统钥匙串拒绝访问，请检查系统凭据授权设置");
            AppError::auth_failed(message, Some(tag))
        }
        KeychainBackendError::NotFound => {
            let message = format!("{context}：系统钥匙串中未配置该账号的 API 密钥");
            AppError::auth_failed(message, Some("category=NotFound".to_string()))
        }
        KeychainBackendError::Unavailable(_) => {
            let tag = format_controlled_tag("Unavailable", status_code);
            let message = format!("{context}：系统钥匙串服务不可用（{tag}）");
            AppError::io_error(message)
        }
        KeychainBackendError::Io(_) => {
            let tag = format_controlled_tag("Io", status_code);
            let message = format!("{context}：系统钥匙串读写失败（{tag}）");
            AppError::io_error(message)
        }
    }
}

pub(super) fn map_native_keychain_error(err: NativeKeychainError) -> KeychainBackendError {
    match err {
        NativeKeychainError::AccessDenied(code) => {
            KeychainBackendError::AccessDenied(format!("os_status={code}"))
        }
        NativeKeychainError::NotFound => KeychainBackendError::NotFound,
        NativeKeychainError::Unavailable(code) => {
            KeychainBackendError::Unavailable(format!("os_status={code}"))
        }
        NativeKeychainError::Io(code) => KeychainBackendError::Io(format!("os_status={code}")),
    }
}

pub(super) fn decode_native_secret_bytes(
    mut raw: Vec<u8>,
) -> Result<SecretString, KeychainBackendError> {
    if raw.is_empty() {
        zeroize_bytes(&mut raw);
        return Err(KeychainBackendError::NotFound);
    }
    match String::from_utf8(raw) {
        Ok(text) => {
            let secret = SecretString::new(text);
            if validate_secret_value(&secret).is_err() {
                return Err(KeychainBackendError::Io(String::new()));
            }
            Ok(secret)
        }
        Err(err) => {
            let mut invalid = err.into_bytes();
            zeroize_bytes(&mut invalid);
            Err(KeychainBackendError::Io(String::new()))
        }
    }
}

/// 系统凭据后端抽象（生产使用 `OsKeychainBackend`，单测注入离线 Mock）
pub trait KeychainBackend: Send + Sync {
    /// 写入或覆盖指定 service + account 的密钥
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError>;

    /// 读取指定 service + account 的密钥
    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError>;

    /// 删除指定 service + account 的密钥
    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError>;
}
