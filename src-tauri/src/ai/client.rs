//! OpenAI 兼容 SSE 流式 Commit Message 客户端（纯标准库 HTTP + 零落盘加固 curl HTTPS，零 reqwest / 零平台条件分支）

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::sync::atomic::{compiler_fence, AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::ai::context::AiCommitContext;
use crate::ai::keychain::{
    normalize_account_name, sanitize_keychain_diagnostic, KeychainManager, SecretString,
};
use crate::ipc::{sanitize_diagnostic, AppError, IpcStreamFrame};
use crate::platform::{WindowsFlagsSink, CREATE_NO_WINDOW};

mod config;
mod curl;
mod endpoint;
mod http;
mod http_transport;
mod parse;
mod secret;
mod stream;
mod tcp;
mod url_security;

pub use config::AiCancelHandle;
pub use config::AiClientConfig;
pub use config::AiGenerationResult;
pub use config::AiParsedCommitMessage;
pub use config::AiStreamIdentity;
pub use config::AiStreamSessionRegistry;
use config::ASYNC_RECV_POLL_SLICE;
use config::BACKPRESSURE_RETRY_SLICE;
use config::CONNECT_STEP_MS;
use config::ERROR_BODY_READ_CAP;
use config::MAX_ACCUMULATED_RESPONSE_BYTES;
use config::MAX_ERROR_BODY_BYTES;
use config::MAX_ERROR_EXCERPT_CHARS;
use config::MAX_HTTP_HEADER_BYTES;
use config::MAX_SSE_EVENT_BYTES;
use config::MAX_SSE_LINE_BYTES;
use config::POLL_SLICE;
use config::SECRET_LEAK_BLOCKED_MESSAGE;
#[cfg(test)]
use config::STREAM_STATE_TERMINAL;
use config::TRANSPORT_CHANNEL_CAPACITY;
#[cfg(test)]
use curl::build_https_curl_command;
#[cfg(test)]
use curl::build_https_curl_stdin_config;
#[cfg(test)]
use curl::escape_curl_config_data_raw;
#[cfg(test)]
use curl::escape_curl_config_value;
use curl::run_https_curl_transport;
pub use endpoint::normalize_chat_completions_url;
pub use endpoint::normalize_endpoint_fingerprint;
pub use endpoint::normalize_endpoint_fingerprint_with_options;
use endpoint::parse_and_normalize_endpoint;
use endpoint::EndpointScheme;
use endpoint::ParsedEndpoint;
use http::build_chat_completions_body;
use http::map_http_error_status;
use http::try_extract_http_head;
use http::ChunkedBodyDecoder;
use http::ParsedHttpHead;
use http::TransportEvent;
use http::TransportParams;
use http_transport::run_http_tcp_transport;
pub use parse::parse_commit_message;
pub use parse::strip_outer_commit_fence;
pub use parse::SseIncrementalDecoder;
#[cfg(test)]
use secret::encode_base64_standard;
use secret::make_cancelled_error;
use secret::make_retryable_io_error;
use secret::make_secret_leak_blocked_error;
#[cfg(test)]
use secret::percent_encode_rfc3986;
use secret::scrub_app_error;
use secret::scrub_text;
use secret::zeroize_string;
use secret::StreamFrameEmitter;
use secret::StreamSecretGuard;
use secret::ZeroizingBytes;
pub use stream::stream_commit_message;
use tcp::close_tcp_stream;
use tcp::connect_tcp_with_timeout_and_cancel;
use tcp::run_transport_blocking;
use tcp::send_transport_event;
use tcp::write_all_with_cancel_and_timeout;
use url_security::detect_base_url_credential_injection;
pub use url_security::BASE_URL_CREDENTIAL_KEYS;
pub use url_security::MAX_BASE_URL_PERCENT_DECODE_ROUNDS;

#[cfg(test)]
mod tests;
