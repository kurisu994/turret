use super::*;

/// 向有界同步传输通道发送事件：实施背压并在取消或接收端关闭时立刻退出，杜绝阻塞死锁
pub(super) fn send_transport_event(
    tx: &mpsc::SyncSender<TransportEvent>,
    params: &TransportParams,
    event: TransportEvent,
) -> bool {
    let mut pending = event;
    loop {
        match tx.try_send(pending) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(returned)) => {
                if params.should_stop() {
                    return false;
                }
                pending = returned;
                thread::sleep(BACKPRESSURE_RETRY_SLICE);
            }
        }
    }
}

/// 在后台阻塞线程中执行实际传输（HTTP 走 `std::net::TcpStream`，HTTPS 走零落盘加固 `curl` 子进程）
pub(super) fn run_transport_blocking(
    params: &TransportParams,
    tx: &mpsc::SyncSender<TransportEvent>,
) {
    match params.endpoint.scheme {
        EndpointScheme::Http => run_http_tcp_transport(params, tx),
        EndpointScheme::Https => run_https_curl_transport(params, tx),
    }
}

/// 解析目标网络地址：IP 字面量与 `localhost` 零阻塞直达，普通域名直接在当前受控传输线程解析（绝不派生孤儿线程）
fn resolve_target_addrs(
    host: &str,
    port: u16,
    params: &TransportParams,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, TransportEvent> {
    if params.should_stop() {
        return Err(TransportEvent::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
            format!(
                "连接 AI 服务超时（{}ms）",
                params.connect_timeout.as_millis()
            ),
        ))));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ]);
    }

    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map(|iter| iter.collect())
        .map_err(|err| {
            TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                "解析 AI 服务地址失败: {err}"
            ))))
        })?;

    if params.should_stop() {
        return Err(TransportEvent::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
            format!(
                "解析 AI 服务地址超时（{}ms）",
                params.connect_timeout.as_millis()
            ),
        ))));
    }
    if addrs.is_empty() {
        return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
            "未能解析到可用的 AI 服务网络地址",
        ))));
    }

    Ok(addrs)
}

/// 可取消、短步长、零孤儿线程的 TCP 建连辅助（全部执行于受控阻塞任务内，返回前连接尝试必然彻底退出）
pub(super) fn connect_tcp_with_timeout_and_cancel(
    params: &TransportParams,
) -> Result<TcpStream, TransportEvent> {
    if params.should_stop() {
        return Err(TransportEvent::Cancelled);
    }

    let deadline = Instant::now() + params.connect_timeout;
    let mut active_addrs = resolve_target_addrs(
        &params.endpoint.host,
        params.endpoint.port,
        params,
        deadline,
    )?;
    let mut last_err: Option<std::io::Error> = None;
    let mut step_idx = 0usize;

    while !active_addrs.is_empty() {
        if params.should_stop() {
            return Err(TransportEvent::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                format!(
                    "连接 AI 服务超时（{}ms）",
                    params.connect_timeout.as_millis()
                ),
            ))));
        }

        let step_ms = CONNECT_STEP_MS[step_idx.min(CONNECT_STEP_MS.len() - 1)];
        let step_budget = Duration::from_millis(step_ms);
        let mut retryable_addrs = Vec::new();

        for addr in active_addrs {
            if params.should_stop() {
                return Err(TransportEvent::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                    format!(
                        "连接 AI 服务超时（{}ms）",
                        params.connect_timeout.as_millis()
                    ),
                ))));
            }
            let slice = remaining.min(step_budget);
            match TcpStream::connect_timeout(&addr, slice) {
                Ok(stream) => {
                    if params.should_stop() {
                        close_tcp_stream(stream);
                        return Err(TransportEvent::Cancelled);
                    }
                    return Ok(stream);
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) =>
                {
                    last_err = Some(err);
                    retryable_addrs.push(addr);
                }
                Err(err) => {
                    // 硬错误（如 ConnectionRefused）不重试当前地址，立即转向下一候选地址
                    last_err = Some(err);
                }
            }
        }

        active_addrs = retryable_addrs;
        step_idx += 1;
    }

    if params.should_stop() {
        return Err(TransportEvent::Cancelled);
    }

    if last_err
        .as_ref()
        .is_some_and(|err| err.kind() == ErrorKind::TimedOut)
        || Instant::now() >= deadline
    {
        return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
            format!(
                "连接 AI 服务超时（{}ms）",
                params.connect_timeout.as_millis()
            ),
        ))));
    }

    let detail = last_err
        .map(|err| err.to_string())
        .unwrap_or_else(|| "unknown connect failure".to_string());
    Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
        format!("连接 AI 服务失败: {detail}"),
    ))))
}

pub(super) fn write_all_with_cancel_and_timeout(
    stream: &mut TcpStream,
    data: &[u8],
    params: &TransportParams,
) -> Result<(), TransportEvent> {
    let mut written = 0usize;
    let mut last_activity = Instant::now();
    let write_step = POLL_SLICE.min(params.idle_timeout.max(Duration::from_millis(1)));
    let _ = stream.set_write_timeout(Some(write_step));

    while written < data.len() {
        if params.should_stop() {
            return Err(TransportEvent::Cancelled);
        }
        if last_activity.elapsed() >= params.idle_timeout {
            return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                format!(
                    "发送 AI 请求超时（空闲超过 {}ms）",
                    params.idle_timeout.as_millis()
                ),
            ))));
        }

        let end = (written + 8192).min(data.len());
        match stream.write(&data[written..end]) {
            Ok(0) => {
                return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                    "发送 AI 请求时远端关闭连接",
                ))));
            }
            Ok(n) => {
                written += n;
                last_activity = Instant::now();
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => {
                return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                    format!("发送 AI 请求失败: {err}"),
                ))));
            }
        }
    }

    let _ = stream.flush();
    Ok(())
}

pub(super) fn close_tcp_stream(stream: TcpStream) {
    let _ = stream.shutdown(Shutdown::Both);
    drop(stream);
}
