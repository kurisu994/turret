use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EndpointScheme {
    Http,
    Https,
}

impl EndpointScheme {
    fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedEndpoint {
    pub(super) scheme: EndpointScheme,
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) host_header: String,
    pub(super) request_target: String,
    pub(super) full_url: String,
}

/// 合并路径中的连续斜杠并移除尾部多余斜杠
fn collapse_path_slashes(raw_path: &str) -> String {
    let mut collapsed = String::with_capacity(raw_path.len());
    let mut prev_slash = false;
    for ch in raw_path.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
                prev_slash = true;
            }
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    while collapsed.ends_with('/') {
        collapsed.pop();
    }
    collapsed
}

/// 判断主机名是否属于本机回环地址（`localhost` / `127.0.0.0/8` / `[::1]`）
fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback(),
        Err(_) => false,
    }
}

/// 解析并校验 authority（支持域名、IPv4、严格校验的方括号 IPv6 及可选非零端口，拒绝凭据、花括号与非 IPv6 方括号）
fn parse_authority(authority: &str, default_port: u16) -> Result<(String, u16, String), AppError> {
    if authority.is_empty() {
        return Err(AppError::invalid_input("AI Base URL 缺少有效主机名"));
    }
    if authority.contains('@') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能在主机段内嵌认证凭据，请通过系统钥匙串配置 API Key",
        ));
    }
    if authority.contains('{') || authority.contains('}') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含花括号 ({ / }) 表达式",
        ));
    }

    if let Some(after_open) = authority.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            return Err(AppError::invalid_input(
                "AI Base URL 的 IPv6 主机地址缺少闭合方括号",
            ));
        };
        let ipv6_host = &after_open[..close_idx];
        if ipv6_host.is_empty() || ipv6_host.parse::<Ipv6Addr>().is_err() {
            return Err(AppError::invalid_input(
                "AI Base URL 包含非法的 IPv6 主机地址",
            ));
        }
        let rest = &after_open[close_idx + 1..];
        if rest.contains('[') || rest.contains(']') {
            return Err(AppError::invalid_input(
                "AI Base URL 主机段包含多余或非法的方括号",
            ));
        }
        let port = if rest.is_empty() {
            default_port
        } else if let Some(port_str) = rest.strip_prefix(':') {
            parse_valid_port(port_str)?
        } else {
            return Err(AppError::invalid_input(
                "AI Base URL 的 IPv6 主机后包含非法端口格式",
            ));
        };
        return Ok((ipv6_host.to_string(), port, authority.to_string()));
    }

    if authority.contains('[') || authority.contains(']') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含非 IPv6 方括号 ([ / ])",
        ));
    }

    let colon_count = authority.bytes().filter(|&b| b == b':').count();
    if colon_count > 1 {
        return Err(AppError::invalid_input(
            "AI Base URL 主机段包含多个冒号（IPv6 地址须使用方括号包裹）",
        ));
    }

    let (host, port) = if let Some((h, port_str)) = authority.split_once(':') {
        (h, parse_valid_port(port_str)?)
    } else {
        (authority, default_port)
    };

    if host.is_empty()
        || host == "."
        || host == ".."
        || host.starts_with('.')
        || host.contains("..")
        || host.bytes().any(|b| {
            matches!(
                b,
                b'\\'
                    | b'['
                    | b']'
                    | b'{'
                    | b'}'
                    | b'@'
                    | b'/'
                    | b'?'
                    | b'#'
                    | b'%'
                    | b'"'
                    | b'\''
                    | b'<'
                    | b'>'
                    | b'`'
                    | b','
                    | b';'
            )
        })
    {
        return Err(AppError::invalid_input("AI Base URL 主机名格式无效"));
    }

    // 纯数字/点号组合必须是严格四段 IPv4，拒绝缩写/十进制整数 IP 绕过回环判定
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') && host.parse::<Ipv4Addr>().is_err() {
        return Err(AppError::invalid_input(
            "AI Base URL 包含非法的 IPv4 主机地址",
        ));
    }

    Ok((host.to_string(), port, authority.to_string()))
}

fn parse_valid_port(port_str: &str) -> Result<u16, AppError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::invalid_input("AI Base URL 端口号格式无效"));
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| AppError::invalid_input("AI Base URL 端口号超出有效范围"))?;
    if port == 0 {
        return Err(AppError::invalid_input("AI Base URL 端口号不能为 0"));
    }
    Ok(port)
}

/// 解析并归一化 OpenAI Chat Completions 端点结构（与前端 URL 安全策略严格对齐）
pub(super) fn parse_and_normalize_endpoint(
    base_url: &str,
    allow_insecure_remote_http: bool,
) -> Result<ParsedEndpoint, AppError> {
    if base_url.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含控制字符或换行符",
        ));
    }

    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input("AI Base URL 不能为空"));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含空白或控制字符",
        ));
    }
    if trimmed.contains('?') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含查询参数 (?)，请勿在地址中携带凭据或参数",
        ));
    }
    if trimmed.contains('#') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含片段标识符 (#)",
        ));
    }
    if trimmed.contains('{') || trimmed.contains('}') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含花括号 ({ / }) 表达式",
        ));
    }
    if trimmed.contains('\\') {
        return Err(AppError::invalid_input("AI Base URL 不能包含反斜杠 (\\)"));
    }

    let Some((raw_scheme, rest)) = trimmed.split_once("://") else {
        return Err(AppError::invalid_input(
            "AI Base URL 必须包含 http:// 或 https:// 协议前缀",
        ));
    };

    let scheme = if raw_scheme.eq_ignore_ascii_case("http") {
        EndpointScheme::Http
    } else if raw_scheme.eq_ignore_ascii_case("https") {
        EndpointScheme::Https
    } else {
        return Err(AppError::invalid_input(
            "AI Base URL 仅支持 http:// 或 https:// 协议",
        ));
    };

    let auth_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let raw_path = &rest[auth_end..];

    detect_base_url_credential_injection(trimmed, raw_path)?;

    if raw_path.contains('[') || raw_path.contains(']') {
        return Err(AppError::invalid_input(
            "AI Base URL 路径不能包含方括号 ([ / ])",
        ));
    }

    let (host, port, host_header) = parse_authority(authority, scheme.default_port())?;

    if scheme == EndpointScheme::Http && !is_loopback_host(&host) && !allow_insecure_remote_http {
        return Err(AppError::invalid_input(
            "非回环远程地址默认强制要求 https:// 协议；仅本机回环地址或显式启用 allow_insecure_remote_http 时允许 http://",
        ));
    }

    let collapsed_path = collapse_path_slashes(raw_path);
    let normalized_path = if collapsed_path.ends_with("/chat/completions") {
        collapsed_path
    } else if collapsed_path.ends_with("/v1") {
        format!("{collapsed_path}/chat/completions")
    } else {
        format!("{collapsed_path}/v1/chat/completions")
    };

    let full_url = format!("{}://{}{}", scheme.as_str(), host_header, normalized_path);

    Ok(ParsedEndpoint {
        scheme,
        host,
        port,
        host_header,
        request_target: normalized_path,
        full_url,
    })
}

impl ParsedEndpoint {
    /// 生成与协议默认端口、主机大小写、IPv6 展开形态无关的权威规范化端点指纹
    fn canonical_fingerprint(&self) -> String {
        let canonical_host = if let Ok(v6) = self.host.parse::<Ipv6Addr>() {
            format!("[{v6}]")
        } else {
            self.host.to_ascii_lowercase()
        };
        if self.port == self.scheme.default_port() {
            format!(
                "{}://{}{}",
                self.scheme.as_str(),
                canonical_host,
                self.request_target
            )
        } else {
            format!(
                "{}://{}:{}{}",
                self.scheme.as_str(),
                canonical_host,
                self.port,
                self.request_target
            )
        }
    }
}

/// 归一化 OpenAI 兼容 Chat Completions 完整请求 URL
///
/// 安全与归一化规则（与前端设置校验完全对齐）：
/// - 拒绝空串、空白/控制字符、任何 query (`?`)、fragment (`#`)、userinfo (`@`)、花括号 (`{}`)、非 IPv6 方括号 (`[]`)、反斜杠与端口 `0`；
/// - 仅支持 `http://` 与 `https://`，默认对非回环主机（非 `localhost` / `127.0.0.0/8` / `[::1]`）强制要求 `https://`；
/// - 路径已以 `/chat/completions` 结尾时原样保留；以 `/v1` 结尾时补全 `/chat/completions`；其余情况补全 `/v1/chat/completions`。
pub fn normalize_chat_completions_url(base_url: &str) -> Result<String, AppError> {
    parse_and_normalize_endpoint(base_url, false).map(|endpoint| endpoint.full_url)
}

/// 计算 AI 服务 Base URL 的权威规范化端点指纹（供 `keychain.rs` 与 `lib.rs` 做端点绑定比对）：
/// - 强制经过完整 Base URL 安全校验（默认禁止非回环明文 `http://`）；
/// - 协议与主机统一转小写、IPv6 采用标准压缩形式、省略协议默认端口（http:80 / https:443），
///   并补齐标准 Chat Completions 路径（例如 `https://api.openai.com/v1/chat/completions`）。
pub fn normalize_endpoint_fingerprint(base_url: &str) -> Result<String, AppError> {
    normalize_endpoint_fingerprint_with_options(base_url, false)
}

/// 按指定明文远程 HTTP 策略计算 AI 服务 Base URL 的权威规范化端点指纹
pub fn normalize_endpoint_fingerprint_with_options(
    base_url: &str,
    allow_insecure_remote_http: bool,
) -> Result<String, AppError> {
    parse_and_normalize_endpoint(base_url, allow_insecure_remote_http)
        .map(|endpoint| endpoint.canonical_fingerprint())
}
