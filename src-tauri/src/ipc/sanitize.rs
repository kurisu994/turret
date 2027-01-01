/// 对错误消息与 stderr 诊断文本执行统一凭据脱敏（屏蔽 Bearer/Basic、URL 凭据、环境变量/自定义认证头键值对、JSON 凭据与常见令牌前缀）
pub fn sanitize_diagnostic(raw: &str) -> String {
    let step1 = redact_url_credentials(raw);
    let step2 = redact_auth_schemes(&step1);
    let step3 = redact_kv_secrets(&step2);
    redact_token_prefixes(&step3)
}

/// 对嵌套结构化错误详情（`serde_json::Value`）执行递归脱敏：
/// 1. 任意字符串值均经过 `sanitize_diagnostic`；
/// 2. 对象的敏感键（含下划线环境变量名与自定义认证头名）对应的字符串值统一替换为 `[REDACTED]`。
pub fn sanitize_json_value(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => serde_json::Value::String(sanitize_diagnostic(&text)),
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(sanitize_json_value).collect())
        }
        serde_json::Value::Object(map) => {
            let mut sanitized = serde_json::Map::with_capacity(map.len());
            for (key, val) in map {
                let is_secret_field = is_sensitive_key_name(key.as_bytes());
                let next_val = if is_secret_field {
                    match val {
                        serde_json::Value::Null => serde_json::Value::Null,
                        serde_json::Value::Bool(b) => serde_json::Value::Bool(b),
                        serde_json::Value::String(s) if s.is_empty() => {
                            serde_json::Value::String(String::new())
                        }
                        serde_json::Value::String(_) | serde_json::Value::Number(_) => {
                            serde_json::Value::String("[REDACTED]".to_string())
                        }
                        other => sanitize_json_value(other),
                    }
                } else {
                    sanitize_json_value(val)
                };
                sanitized.insert(key, next_val);
            }
            serde_json::Value::Object(sanitized)
        }
        other => other,
    }
}

mod headers;
mod keys;
mod kv;
mod tokens;
mod url;

use headers::redact_auth_schemes;
pub(crate) use keys::{
    is_sensitive_key_name, is_sensitive_url_query_key, percent_decode_ascii_lossy,
};
use kv::redact_kv_secrets;
use tokens::redact_token_prefixes;
use url::redact_url_credentials;
