//! 仓库路径原始字节与显示文本编码转换。

use crate::ipc::AppError;
use crate::platform::GitRawPath;

/// 非 UTF-8 原始字节路径的无损可往返字符串编码前缀
pub(super) const RAW_PATH_HEX_PREFIX: &str = "gitraw:";

/// 字面以 `gitraw:` 开头的合法 UTF-8 路径的无碰撞转义前缀（`l` 非十六进制字符，与 `<hex>` 永不碰撞）
pub(super) const RAW_PATH_LIT_PREFIX: &str = "gitraw:lit:";

/// 将 Git 原始字节路径无损无碰撞编码为 `repo_path`：
/// - 普通合法 UTF-8 路径原样保留；
/// - 包含任意控制字符（如 `\t`、`\n`、`\r`）或修剪后为空（如纯空格文件名 `" "`）的合法 UTF-8 路径，
///   以及非 UTF-8 原始字节序列统一编码为 `gitraw:<hex>`，确保通过冻结 IPC 的 `validate_required_token` 校验并 100% 无损往返；
/// - 其余字面以 `gitraw:` 开头的合法 UTF-8 路径转义为 `gitraw:lit:<原串>`（由于 `l` 非十六进制字符，二者 100% 永不碰撞）。
pub fn encode_repo_path_bytes(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    match std::str::from_utf8(raw) {
        Ok(utf8) => {
            if utf8.trim().is_empty() || utf8.chars().any(char::is_control) {
                let raw_path = GitRawPath::from_bytes(raw);
                format!("{RAW_PATH_HEX_PREFIX}{}", raw_path.raw_bytes_hex)
            } else if utf8.starts_with(RAW_PATH_HEX_PREFIX) {
                format!("{RAW_PATH_LIT_PREFIX}{utf8}")
            } else {
                utf8.to_string()
            }
        }
        Err(_) => {
            let raw_path = GitRawPath::from_bytes(raw);
            format!("{RAW_PATH_HEX_PREFIX}{}", raw_path.raw_bytes_hex)
        }
    }
}

/// 将无碰撞编码的 `repo_path` 无损还原为 Git 原始字节序列，非法转义或畸形十六进制返回 `InvalidInput`
pub fn decode_repo_path_bytes(encoded: &str) -> Result<Vec<u8>, AppError> {
    if let Some(literal) = encoded.strip_prefix(RAW_PATH_LIT_PREFIX) {
        if literal.is_empty() {
            return Err(AppError::invalid_input(
                "Malformed empty gitraw:lit: repository path",
            ));
        }
        return Ok(literal.as_bytes().to_vec());
    }

    if let Some(hex) = encoded.strip_prefix(RAW_PATH_HEX_PREFIX) {
        if hex.is_empty() {
            return Err(AppError::invalid_input(
                "Malformed empty gitraw: hex repository path",
            ));
        }
        let raw = GitRawPath {
            raw_bytes_hex: hex.to_string(),
            display_lossy: String::new(),
        };
        return raw.to_bytes().map_err(|err| {
            AppError::invalid_input(format!("Malformed gitraw hex repository path: {err}"))
        });
    }

    Ok(encoded.as_bytes().to_vec())
}
