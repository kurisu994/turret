use super::*;

pub(super) fn run_http_tcp_transport(
    params: &TransportParams,
    tx: &mpsc::SyncSender<TransportEvent>,
) {
    let mut stream = match connect_tcp_with_timeout_and_cancel(params) {
        Ok(s) => s,
        Err(event) => {
            let _ = send_transport_event(tx, params, event);
            return;
        }
    };

    let _ = stream.set_nodelay(true);

    // 构造 HTTP/1.1 POST 请求头并发送，发送完毕后立即清零含密钥的临时字节缓冲
    let mut request_head = String::with_capacity(256);
    let _ = write!(
        request_head,
        "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Turret/{}\r\nAccept: text/event-stream\r\nContent-Type: application/json\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        params.endpoint.request_target,
        params.endpoint.host_header,
        env!("CARGO_PKG_VERSION"),
        params.secret.expose_secret(),
        params.body.len()
    );
    let request_head_bytes = ZeroizingBytes::new(request_head.into_bytes());
    let head_write_res =
        write_all_with_cancel_and_timeout(&mut stream, request_head_bytes.as_slice(), params);
    drop(request_head_bytes);

    if let Err(event) = head_write_res {
        close_tcp_stream(stream);
        let _ = send_transport_event(tx, params, event);
        return;
    }

    if let Err(event) = write_all_with_cancel_and_timeout(&mut stream, &params.body, params) {
        close_tcp_stream(stream);
        let _ = send_transport_event(tx, params, event);
        return;
    }

    // 读取阶段使用短 read_timeout 轮询取消与空闲超时，确保断开及时生效
    let read_step = POLL_SLICE.min(params.idle_timeout.max(Duration::from_millis(1)));
    let _ = stream.set_read_timeout(Some(read_step));

    let mut last_activity = Instant::now();
    let mut header_buf = Vec::with_capacity(1024);
    let mut read_buf = [0u8; 4096];

    let head = loop {
        if params.should_stop() {
            close_tcp_stream(stream);
            let _ = send_transport_event(tx, params, TransportEvent::Cancelled);
            return;
        }
        if last_activity.elapsed() >= params.idle_timeout {
            close_tcp_stream(stream);
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                    "等待 AI 响应头空闲超时（{}ms）",
                    params.idle_timeout.as_millis()
                )))),
            );
            return;
        }

        match stream.read(&mut read_buf) {
            Ok(0) => {
                close_tcp_stream(stream);
                let _ = send_transport_event(
                    tx,
                    params,
                    TransportEvent::Failed(Box::new(make_retryable_io_error(
                        "AI 服务在返回完整 HTTP 响应头前关闭了连接",
                    ))),
                );
                return;
            }
            Ok(n) => {
                last_activity = Instant::now();
                header_buf.extend_from_slice(&read_buf[..n]);
                match try_extract_http_head(&mut header_buf, false) {
                    Ok(Some(parsed_head)) => break parsed_head,
                    Ok(None) => continue,
                    Err(err) => {
                        close_tcp_stream(stream);
                        let _ =
                            send_transport_event(tx, params, TransportEvent::Failed(Box::new(err)));
                        return;
                    }
                }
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
                close_tcp_stream(stream);
                let _ = send_transport_event(
                    tx,
                    params,
                    TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                        "读取 AI HTTP 响应头失败: {err}"
                    )))),
                );
                return;
            }
        }
    };

    // 非 2xx 状态码：有界读取部分错误体用于脱敏诊断，随后立刻关闭连接
    if !(200..300).contains(&head.status_code) {
        let error_body = read_http_error_body(&mut stream, &head, &header_buf, params);
        close_tcp_stream(stream);
        let app_err = map_http_error_status(
            head.status_code,
            &head.status_reason,
            &error_body,
            params.secret.expose_secret(),
        );
        let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(app_err)));
        return;
    }

    let framing_delimited = head.is_chunked || head.content_length.is_some();
    if !send_transport_event(tx, params, TransportEvent::Head { framing_delimited }) {
        close_tcp_stream(stream);
        return;
    }

    // 2xx 流式正文：严格按 Transfer-Encoding: chunked / Content-Length / Connection: close 校验协议完整性
    let mut chunked = if head.is_chunked {
        Some(ChunkedBodyDecoder::new())
    } else {
        None
    };
    let mut remaining_length = head.content_length;

    // 先处理紧跟在响应头后的初始正文分片
    if !header_buf.is_empty() {
        match dispatch_http_body_slice(&header_buf, &mut chunked, &mut remaining_length, params, tx)
        {
            Ok(true) => {
                close_tcp_stream(stream);
                let _ = send_transport_event(tx, params, TransportEvent::Eof);
                return;
            }
            Ok(false) => {
                last_activity = Instant::now();
            }
            Err(event) => {
                close_tcp_stream(stream);
                let _ = send_transport_event(tx, params, event);
                return;
            }
        }
    }

    if remaining_length == Some(0) {
        close_tcp_stream(stream);
        let _ = send_transport_event(tx, params, TransportEvent::Eof);
        return;
    }

    loop {
        if params.should_stop() {
            close_tcp_stream(stream);
            let _ = send_transport_event(tx, params, TransportEvent::Cancelled);
            return;
        }
        if last_activity.elapsed() >= params.idle_timeout {
            close_tcp_stream(stream);
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                    "AI 流式响应空闲超时（{}ms 内无新数据）",
                    params.idle_timeout.as_millis()
                )))),
            );
            return;
        }

        match stream.read(&mut read_buf) {
            Ok(0) => {
                close_tcp_stream(stream);
                if chunked
                    .as_ref()
                    .is_some_and(|decoder| !decoder.is_finished())
                {
                    let _ = send_transport_event(
                        tx,
                        params,
                        TransportEvent::Failed(Box::new(make_retryable_io_error(
                            "AI chunked 响应流缺少 0 长度终结块，响应不完整",
                        ))),
                    );
                    return;
                }
                if let Some(rem) = remaining_length.filter(|&rem| rem > 0) {
                    let _ = send_transport_event(
                        tx,
                        params,
                        TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                            "AI HTTP 响应体在 EOF 前未收齐全部字节（仍缺少 {rem} 字节）"
                        )))),
                    );
                    return;
                }
                let _ = send_transport_event(tx, params, TransportEvent::Eof);
                return;
            }
            Ok(n) => {
                match dispatch_http_body_slice(
                    &read_buf[..n],
                    &mut chunked,
                    &mut remaining_length,
                    params,
                    tx,
                ) {
                    Ok(true) => {
                        close_tcp_stream(stream);
                        let _ = send_transport_event(tx, params, TransportEvent::Eof);
                        return;
                    }
                    Ok(false) => {
                        // 背压等待不计入上游空闲超时
                        last_activity = Instant::now();
                    }
                    Err(event) => {
                        close_tcp_stream(stream);
                        let _ = send_transport_event(tx, params, event);
                        return;
                    }
                }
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
                close_tcp_stream(stream);
                let _ = send_transport_event(
                    tx,
                    params,
                    TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                        "读取 AI 流式响应失败: {err}"
                    )))),
                );
                return;
            }
        }
    }
}

/// 分发一段原始 HTTP 正文字节，返回 `Ok(true)` 表示响应体已按协议边界完整结束
fn dispatch_http_body_slice(
    raw: &[u8],
    chunked: &mut Option<ChunkedBodyDecoder>,
    remaining_length: &mut Option<usize>,
    params: &TransportParams,
    tx: &mpsc::SyncSender<TransportEvent>,
) -> Result<bool, TransportEvent> {
    if let Some(decoder) = chunked.as_mut() {
        let decoded = decoder
            .feed(raw)
            .map_err(|err| TransportEvent::Failed(Box::new(err)))?;
        if !decoded.is_empty() && !send_transport_event(tx, params, TransportEvent::Bytes(decoded))
        {
            return Err(TransportEvent::Cancelled);
        }
        return Ok(decoder.is_finished());
    }

    let slice = if let Some(rem) = remaining_length.as_mut() {
        let take = (*rem).min(raw.len());
        *rem -= take;
        &raw[..take]
    } else {
        raw
    };

    if !slice.is_empty() && !send_transport_event(tx, params, TransportEvent::Bytes(slice.to_vec()))
    {
        return Err(TransportEvent::Cancelled);
    }

    Ok(*remaining_length == Some(0))
}

fn read_http_error_body(
    stream: &mut TcpStream,
    head: &ParsedHttpHead,
    initial: &[u8],
    params: &TransportParams,
) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut chunked = if head.is_chunked {
        Some(ChunkedBodyDecoder::new())
    } else {
        None
    };
    let mut remaining_length = head.content_length;

    let push_slice = |slice: &[u8],
                      out: &mut Vec<u8>,
                      chunked_dec: &mut Option<ChunkedBodyDecoder>,
                      rem_len: &mut Option<usize>|
     -> bool {
        if let Some(dec) = chunked_dec.as_mut() {
            if let Ok(decoded) = dec.feed(slice) {
                let space = MAX_ERROR_BODY_BYTES.saturating_sub(out.len());
                out.extend_from_slice(&decoded[..decoded.len().min(space)]);
                return dec.is_finished() || out.len() >= MAX_ERROR_BODY_BYTES;
            }
            return true;
        }
        let capped = if let Some(rem) = rem_len.as_mut() {
            let take = (*rem).min(slice.len());
            *rem -= take;
            &slice[..take]
        } else {
            slice
        };
        let space = MAX_ERROR_BODY_BYTES.saturating_sub(out.len());
        out.extend_from_slice(&capped[..capped.len().min(space)]);
        *rem_len == Some(0) || out.len() >= MAX_ERROR_BODY_BYTES
    };

    if !initial.is_empty()
        && push_slice(initial, &mut collected, &mut chunked, &mut remaining_length)
    {
        return collected;
    }

    let deadline = Instant::now() + params.idle_timeout.min(ERROR_BODY_READ_CAP);
    let mut buf = [0u8; 2048];
    while Instant::now() < deadline && !params.should_stop() {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if push_slice(
                    &buf[..n],
                    &mut collected,
                    &mut chunked,
                    &mut remaining_length,
                ) {
                    break;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    collected
}
