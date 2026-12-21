//! 纯标准库模拟 SSE HTTP 服务端（支持字节级分片、UTF-8 跨边界切片、写超时与真断连监控）

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// 模拟 SSE 连接退出原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisconnectReason {
    Completed,
    ClientClosed,
    ClientReset,
    Timeout,
    IoError(String),
    ServerShutdown,
}

/// 单个待发送字节分片及其发送前延迟
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseChunk {
    pub bytes: Vec<u8>,
    pub delay: Duration,
}

/// 可编程 SSE 响应脚本
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseScript {
    pub status_code: u16,
    pub status_reason: String,
    pub headers: Vec<(String, String)>,
    pub chunks: Vec<SseChunk>,
    pub hang_after_chunks: bool,
    pub io_timeout: Duration,
}

impl Default for SseScript {
    fn default() -> Self {
        Self::new()
    }
}

impl SseScript {
    /// 创建默认 200 OK `text/event-stream` SSE 脚本
    pub fn new() -> Self {
        Self {
            status_code: 200,
            status_reason: "OK".to_string(),
            headers: vec![
                (
                    "Content-Type".to_string(),
                    "text/event-stream; charset=utf-8".to_string(),
                ),
                ("Cache-Control".to_string(), "no-cache".to_string()),
            ],
            chunks: Vec::new(),
            hang_after_chunks: false,
            io_timeout: SOCKET_IO_TIMEOUT,
        }
    }

    /// 设置自定义 HTTP 状态码与原因短语
    pub fn with_status(mut self, status_code: u16, status_reason: impl Into<String>) -> Self {
        self.status_code = status_code;
        self.status_reason = status_reason.into();
        self
    }

    /// 追加或覆盖自定义响应头
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        let value = value.into();
        if let Some((_, existing)) = self
            .headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(&name))
        {
            *existing = value;
        } else {
            self.headers.push((name, value));
        }
        self
    }

    /// 追加单个原始字节分片
    pub fn push_chunk_bytes(mut self, bytes: impl Into<Vec<u8>>, delay: Duration) -> Self {
        self.chunks.push(SseChunk {
            bytes: bytes.into(),
            delay,
        });
        self
    }

    /// 追加单个 UTF-8 文本分片
    pub fn push_chunk_str(self, text: &str, delay: Duration) -> Self {
        self.push_chunk_bytes(text.as_bytes().to_vec(), delay)
    }

    /// 按字节切片长度序列切分 UTF-8 文本（支持在多字节字符内部与 `data:` 帧内部任意位置切断）
    pub fn push_split_str(mut self, text: &str, chunk_sizes: &[usize], delay: Duration) -> Self {
        let raw = text.as_bytes();
        let mut offset = 0usize;
        let mut size_idx = 0usize;
        while offset < raw.len() {
            let requested = chunk_sizes
                .get(size_idx)
                .copied()
                .filter(|&n| n > 0)
                .unwrap_or(raw.len() - offset);
            let end = (offset + requested).min(raw.len());
            self.chunks.push(SseChunk {
                bytes: raw[offset..end].to_vec(),
                delay,
            });
            offset = end;
            if size_idx + 1 < chunk_sizes.len() {
                size_idx += 1;
            }
        }
        self
    }

    /// 设置是否在所有分片发送完成后保持连接挂起，直到客户端断开或服务端关闭
    pub fn with_hang_after_chunks(mut self, hang: bool) -> Self {
        self.hang_after_chunks = hang;
        self
    }

    /// 设置单次连接读写超时时长（用于确定性测试 `DisconnectReason::Timeout`）
    pub fn with_io_timeout(mut self, timeout: Duration) -> Self {
        self.io_timeout = timeout;
        self
    }
}

/// 模拟服务端精确捕获的单次 HTTP 请求记录
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedHttpRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RecordedHttpRequest {
    /// 按大小写无关名称查询请求头值
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// 以 UTF-8 解码请求体（用于断言 JSON payload）
    pub fn body_utf8(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// 绑定 `127.0.0.1:0` 的纯标准库本地模拟 SSE 服务端（Drop 时优雅关闭）
pub struct MockSseServer {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    recorded: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    sent_chunks: Arc<Mutex<Vec<Vec<u8>>>>,
    active_streams: Arc<Mutex<Vec<(usize, TcpStream)>>>,
    disconnect_state: Arc<(Mutex<Vec<Option<DisconnectReason>>>, Condvar)>,
    accept_thread: Option<JoinHandle<()>>,
    worker_threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl MockSseServer {
    /// 使用单个响应脚本启动模拟 SSE 服务端
    pub fn start(script: SseScript) -> std::io::Result<Self> {
        Self::start_sequence(vec![script])
    }

    /// 使用响应脚本队列启动模拟 SSE 服务端（超出队列长度后复用最后一个脚本）
    pub fn start_sequence(scripts: Vec<SseScript>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let sent_chunks = Arc::new(Mutex::new(Vec::new()));
        let active_streams = Arc::new(Mutex::new(Vec::new()));
        let disconnect_state = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let worker_threads = Arc::new(Mutex::new(Vec::new()));

        let queue = if scripts.is_empty() {
            vec![SseScript::new()]
        } else {
            scripts
        };
        let fallback_script = queue.last().cloned().unwrap_or_default();
        let script_queue = Arc::new(Mutex::new(VecDeque::from(queue)));

        let accept_shutdown = Arc::clone(&shutdown);
        let accept_recorded = Arc::clone(&recorded);
        let accept_sent_chunks = Arc::clone(&sent_chunks);
        let accept_active_streams = Arc::clone(&active_streams);
        let accept_disconnect_state = Arc::clone(&disconnect_state);
        let accept_workers = Arc::clone(&worker_threads);
        let accept_queue = Arc::clone(&script_queue);

        let accept_thread = thread::spawn(move || {
            while !accept_shutdown.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        if accept_shutdown.load(Ordering::Acquire) {
                            let _ = stream.shutdown(Shutdown::Both);
                            break;
                        }
                        let script = {
                            let mut guard = accept_queue.lock().expect("sse script queue mutex");
                            guard.pop_front().unwrap_or_else(|| fallback_script.clone())
                        };
                        let conn_index = {
                            let (lock, _) = &*accept_disconnect_state;
                            let mut guard = lock.lock().expect("sse disconnect state mutex");
                            let idx = guard.len();
                            guard.push(None);
                            idx
                        };
                        if let Ok(cloned) = stream.try_clone() {
                            accept_active_streams
                                .lock()
                                .expect("sse active streams mutex")
                                .push((conn_index, cloned));
                        }
                        let conn_shutdown = Arc::clone(&accept_shutdown);
                        let conn_recorded = Arc::clone(&accept_recorded);
                        let conn_sent_chunks = Arc::clone(&accept_sent_chunks);
                        let conn_active_streams = Arc::clone(&accept_active_streams);
                        let conn_disconnect_state = Arc::clone(&accept_disconnect_state);
                        let handle = thread::spawn(move || {
                            handle_connection(
                                conn_index,
                                stream,
                                script,
                                conn_shutdown,
                                conn_recorded,
                                conn_sent_chunks,
                                conn_active_streams,
                                conn_disconnect_state,
                            );
                        });
                        accept_workers
                            .lock()
                            .expect("sse worker list mutex")
                            .push(handle);
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            addr,
            shutdown,
            recorded,
            sent_chunks,
            active_streams,
            disconnect_state,
            accept_thread: Some(accept_thread),
            worker_threads,
        })
    }

    /// 返回绑定地址
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// 构造带路径的完整 `http://127.0.0.1:<port><path>` URL
    pub fn url(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("http://{}{}", self.addr, path)
        } else {
            format!("http://{}/{}", self.addr, path)
        }
    }

    /// 返回服务端已捕获的全部 HTTP 请求快照
    pub fn recorded_requests(&self) -> Vec<RecordedHttpRequest> {
        self.recorded
            .lock()
            .expect("sse recorded requests mutex")
            .clone()
    }

    /// 返回服务端按写入顺序记录的每个实际发送字节分片
    pub fn sent_chunks(&self) -> Vec<Vec<u8>> {
        self.sent_chunks
            .lock()
            .expect("sse sent chunks mutex")
            .clone()
    }

    /// 等待指定连接索引记录退出原因（超时返回 `None`）
    pub fn wait_for_disconnect(
        &self,
        conn_index: usize,
        timeout: Duration,
    ) -> Option<DisconnectReason> {
        let (lock, cvar) = &*self.disconnect_state;
        let deadline = Instant::now() + timeout;
        let mut guard = lock.lock().expect("sse disconnect state mutex");
        loop {
            if let Some(Some(reason)) = guard.get(conn_index).cloned() {
                return Some(reason);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (next_guard, wait_res) = cvar
                .wait_timeout(guard, remaining)
                .expect("sse disconnect condvar");
            guard = next_guard;
            if wait_res.timed_out() {
                return guard.get(conn_index).cloned().flatten();
            }
        }
    }

    /// 返回当前已结束连接的退出原因列表（按连接序号顺序）
    pub fn disconnect_reasons(&self) -> Vec<DisconnectReason> {
        let (lock, _) = &*self.disconnect_state;
        let guard = lock.lock().expect("sse disconnect state mutex");
        guard.iter().flatten().cloned().collect()
    }

    /// 主动触发优雅关闭：先停止接收新连接，再强制关闭全部活动连接并回收工作线程
    pub fn shutdown(&mut self) {
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        let active = {
            let mut guard = self
                .active_streams
                .lock()
                .expect("sse active streams mutex");
            std::mem::take(&mut *guard)
        };
        for (_, stream) in active {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let handles = {
            let mut guard = self.worker_threads.lock().expect("sse worker list mutex");
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl Drop for MockSseServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ConnectionCleanupGuard {
    conn_index: usize,
    reason: Option<DisconnectReason>,
    shutdown: Arc<AtomicBool>,
    active_streams: Arc<Mutex<Vec<(usize, TcpStream)>>>,
    disconnect_state: Arc<(Mutex<Vec<Option<DisconnectReason>>>, Condvar)>,
}

impl ConnectionCleanupGuard {
    fn set_reason(&mut self, reason: DisconnectReason) {
        self.reason = Some(reason);
    }
}

impl Drop for ConnectionCleanupGuard {
    fn drop(&mut self) {
        {
            let mut active = self
                .active_streams
                .lock()
                .expect("sse active streams mutex");
            active.retain(|(idx, _)| *idx != self.conn_index);
        }
        let final_reason = self.reason.take().unwrap_or_else(|| {
            if self.shutdown.load(Ordering::Acquire) {
                DisconnectReason::ServerShutdown
            } else {
                DisconnectReason::ClientReset
            }
        });
        let (lock, cvar) = &*self.disconnect_state;
        let mut guard = lock.lock().expect("sse disconnect state mutex");
        if let Some(slot) = guard.get_mut(self.conn_index) {
            *slot = Some(final_reason);
        }
        cvar.notify_all();
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_connection(
    conn_index: usize,
    mut stream: TcpStream,
    script: SseScript,
    shutdown: Arc<AtomicBool>,
    recorded: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    sent_chunks: Arc<Mutex<Vec<Vec<u8>>>>,
    active_streams: Arc<Mutex<Vec<(usize, TcpStream)>>>,
    disconnect_state: Arc<(Mutex<Vec<Option<DisconnectReason>>>, Condvar)>,
) {
    let mut guard = ConnectionCleanupGuard {
        conn_index,
        reason: None,
        shutdown: Arc::clone(&shutdown),
        active_streams,
        disconnect_state,
    };

    if stream.set_nonblocking(false).is_err() {
        guard.set_reason(DisconnectReason::ClientReset);
        return;
    }
    let _ = stream.set_read_timeout(Some(script.io_timeout));
    let _ = stream.set_write_timeout(Some(script.io_timeout));

    let req = match read_http_request(&mut stream, &shutdown) {
        Ok(req) => req,
        Err(reason) => {
            guard.set_reason(reason);
            return;
        }
    };
    recorded
        .lock()
        .expect("sse recorded requests mutex")
        .push(req);

    if let Err(err) = write_response_headers(&mut stream, &script) {
        guard.set_reason(classify_io_disconnect(&err, &shutdown));
        return;
    }

    for chunk in &script.chunks {
        if !sleep_with_shutdown(chunk.delay, &shutdown) {
            guard.set_reason(DisconnectReason::ServerShutdown);
            return;
        }
        if let Err(err) = stream.write_all(&chunk.bytes).and_then(|()| stream.flush()) {
            guard.set_reason(classify_io_disconnect(&err, &shutdown));
            return;
        }
        sent_chunks
            .lock()
            .expect("sse sent chunks mutex")
            .push(chunk.bytes.clone());
    }

    if script.hang_after_chunks {
        let reason = hold_until_disconnect_or_shutdown(&mut stream, &shutdown);
        guard.set_reason(reason);
    } else if shutdown.load(Ordering::Acquire) {
        guard.set_reason(DisconnectReason::ServerShutdown);
    } else {
        guard.set_reason(DisconnectReason::Completed);
    }
}

fn classify_io_disconnect(err: &std::io::Error, shutdown: &AtomicBool) -> DisconnectReason {
    if shutdown.load(Ordering::Acquire) {
        return DisconnectReason::ServerShutdown;
    }
    match err.kind() {
        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe => {
            DisconnectReason::ClientReset
        }
        ErrorKind::TimedOut | ErrorKind::WouldBlock => DisconnectReason::Timeout,
        _ => DisconnectReason::IoError(err.to_string()),
    }
}

fn read_http_request(
    stream: &mut TcpStream,
    shutdown: &AtomicBool,
) -> Result<RecordedHttpRequest, DisconnectReason> {
    let mut buf = Vec::with_capacity(1024);
    let mut temp = [0_u8; 4096];

    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        match stream.read(&mut temp) {
            Ok(0) => {
                return Err(if shutdown.load(Ordering::Acquire) {
                    DisconnectReason::ServerShutdown
                } else {
                    DisconnectReason::ClientClosed
                });
            }
            Ok(n) => buf.extend_from_slice(&temp[..n]),
            Err(err) => return Err(classify_io_disconnect(&err, shutdown)),
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or(DisconnectReason::ClientClosed)?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or(DisconnectReason::ClientClosed)?
        .to_string();
    let path = parts
        .next()
        .ok_or(DisconnectReason::ClientClosed)?
        .to_string();

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let trimmed_name = name.trim().to_string();
            let trimmed_val = val.trim().to_string();
            if trimmed_name.eq_ignore_ascii_case("content-length") {
                content_length = trimmed_val.parse::<usize>().unwrap_or(0);
            }
            headers.push((trimmed_name, trimmed_val));
        }
    }

    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut temp) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&temp[..n]),
            Err(err) => return Err(classify_io_disconnect(&err, shutdown)),
        }
    }
    body.truncate(content_length);

    Ok(RecordedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn write_response_headers(stream: &mut TcpStream, script: &SseScript) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        script.status_code, script.status_reason
    );
    let mut has_connection = false;
    for (name, value) in &script.headers {
        if name.eq_ignore_ascii_case("connection") {
            has_connection = true;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has_connection {
        head.push_str("Connection: close\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.flush()
}

fn sleep_with_shutdown(delay: Duration, shutdown: &AtomicBool) -> bool {
    if delay.is_zero() {
        return !shutdown.load(Ordering::Acquire);
    }
    let slice = Duration::from_millis(10);
    let mut remaining = delay;
    while !remaining.is_zero() {
        if shutdown.load(Ordering::Acquire) {
            return false;
        }
        let step = remaining.min(slice);
        thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
    !shutdown.load(Ordering::Acquire)
}

fn hold_until_disconnect_or_shutdown(
    stream: &mut TcpStream,
    shutdown: &AtomicBool,
) -> DisconnectReason {
    let mut probe = [0_u8; 64];
    loop {
        if shutdown.load(Ordering::Acquire) {
            return DisconnectReason::ServerShutdown;
        }
        match stream.read(&mut probe) {
            Ok(0) => {
                if shutdown.load(Ordering::Acquire) {
                    return DisconnectReason::ServerShutdown;
                }
                return DisconnectReason::ClientClosed;
            }
            Ok(_) => {}
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if shutdown.load(Ordering::Acquire) {
                    return DisconnectReason::ServerShutdown;
                }
            }
            Err(err) => return classify_io_disconnect(&err, shutdown),
        }
    }
}
