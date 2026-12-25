use super::*;

/// 严格转义 `curl -K -` 单行配置项（URL / Authorization 头）：拒绝全部控制字符，转义反斜杠与双引号
pub(super) fn escape_curl_config_value(raw: &str) -> Result<String, AppError> {
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input("AI 请求配置参数包含非法控制字符"));
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    Ok(out)
}

/// 按 `curl -K -` 双引号语法转义 `data-raw` 内存载荷：转义 `\`、`"`、`\n`、`\r`、`\t` 并拒绝其他非法控制字符
pub(super) fn escape_curl_config_data_raw(raw: &str) -> Result<String, AppError> {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                return Err(AppError::invalid_input("AI 请求 JSON 载荷包含非法控制字符"));
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

fn format_curl_connect_timeout(timeout: Duration) -> String {
    let millis = timeout.as_millis().max(1);
    let secs = millis / 1000;
    let rem_ms = millis % 1000;
    format!("{secs}.{rem_ms:03}")
}

/// 构造加固的 HTTPS `curl` 命令：
/// - 通过 `crate::platform::resolve_trusted_curl_binary()` 定位受信任系统绝对路径可执行文件，绝不盲信完整宿主 `PATH`；
/// - 首位固定 `-q`（禁用 `~/.curlrc`）并加 `-g`（禁用 `{}` / `[]` URL glob 展开）与 `--proto =https`；
/// - `env_clear()` 清除全部继承环境变量，仅注入 `crate::platform::trusted_curl_path_env()` 提供的受信任最小 `PATH`；
/// - 零磁盘临时文件，URL / 鉴权头 / JSON 请求体全部通过 stdin `-K -` 内存直传。
pub(super) fn build_https_curl_command(connect_timeout: Duration) -> Result<Command, AppError> {
    let curl_binary = crate::platform::resolve_trusted_curl_binary().map_err(|err| {
        AppError::io_error(format!("无法定位受信任的系统 curl 可执行文件: {err}"))
    })?;
    let trusted_path = crate::platform::trusted_curl_path_env();
    let connect_timeout_arg = format_curl_connect_timeout(connect_timeout);
    let user_agent_header = format!("User-Agent: Turret/{}", env!("CARGO_PKG_VERSION"));

    let mut cmd = Command::new(&curl_binary);
    cmd.set_windows_creation_flags(CREATE_NO_WINDOW);
    cmd.env_clear();
    if !trusted_path.is_empty() {
        cmd.env("PATH", trusted_path);
    }
    cmd.args([
        "-q",
        "-g",
        "--proto",
        "=https",
        "--http1.1",
        "--no-buffer",
        "--silent",
        "--show-error",
        "--include",
        "--connect-timeout",
        &connect_timeout_arg,
        "-X",
        "POST",
        "-H",
        "Accept: text/event-stream",
        "-H",
        "Content-Type: application/json",
        "-H",
        &user_agent_header,
        "-K",
        "-",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    Ok(cmd)
}

/// 构造通过 `curl -K -` stdin 传入的纯内存配置（含 URL、`Authorization: Bearer` 与 `data-raw` JSON 载荷，零磁盘落盘）
pub(super) fn build_https_curl_stdin_config(
    full_url: &str,
    secret: &str,
    body_bytes: &[u8],
) -> Result<ZeroizingBytes, AppError> {
    let body_str = std::str::from_utf8(body_bytes)
        .map_err(|_| AppError::serialization_error("AI 请求体不是合法 UTF-8 JSON"))?;
    let escaped_url = escape_curl_config_value(full_url)?;
    let mut escaped_secret = escape_curl_config_value(secret)?;
    let escaped_body = escape_curl_config_data_raw(body_str)?;

    let mut config =
        String::with_capacity(escaped_url.len() + escaped_secret.len() + escaped_body.len() + 64);
    config.push_str("url = \"");
    config.push_str(&escaped_url);
    config.push_str("\"\nheader = \"Authorization: Bearer ");
    config.push_str(&escaped_secret);
    config.push_str("\"\ndata-raw = \"");
    config.push_str(&escaped_body);
    config.push_str("\"\n");

    zeroize_string(&mut escaped_secret);
    Ok(ZeroizingBytes::new(config.into_bytes()))
}

/// HTTPS 路径：调用零落盘加固 `curl`（`-q` 首位禁 `~/.curlrc`、`-g` 禁 glob、`env_clear()` 仅留安全 `PATH`，
/// 全部敏感头与请求 JSON 载荷经 stdin `-K -` 内存直传，退出前可靠强杀并 join 全部辅助线程）
pub(super) fn run_https_curl_transport(
    params: &TransportParams,
    tx: &mpsc::SyncSender<TransportEvent>,
) {
    if params.should_stop() {
        let _ = send_transport_event(tx, params, TransportEvent::Cancelled);
        return;
    }

    let stdin_config = match build_https_curl_stdin_config(
        &params.endpoint.full_url,
        params.secret.expose_secret(),
        &params.body,
    ) {
        Ok(cfg) => cfg,
        Err(err) => {
            let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(err)));
            return;
        }
    };

    let mut cmd = match build_https_curl_command(params.connect_timeout) {
        Ok(cmd) => cmd,
        Err(err) => {
            let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(err)));
            return;
        }
    };
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(AppError::io_error(format!(
                    "启动 curl 发起 HTTPS 请求失败: {err}"
                )))),
            );
            return;
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = send_transport_event(
            tx,
            params,
            TransportEvent::Failed(Box::new(AppError::io_error(
                "无法获取 curl 子进程 stdin 管道",
            ))),
        );
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        let _ = send_transport_event(
            tx,
            params,
            TransportEvent::Failed(Box::new(AppError::io_error(
                "无法获取 curl 子进程 stdout 管道",
            ))),
        );
        return;
    };
    let Some(mut stderr) = child.stderr.take() else {
        drop(stdin);
        drop(stdout);
        let _ = child.kill();
        let _ = child.wait();
        let _ = send_transport_event(
            tx,
            params,
            TransportEvent::Failed(Box::new(AppError::io_error(
                "无法获取 curl 子进程 stderr 管道",
            ))),
        );
        return;
    };

    let curl_stop = Arc::new(AtomicBool::new(false));
    let stdin_stop = Arc::clone(&curl_stop);
    let stdin_handle = thread::spawn(move || {
        let raw = stdin_config.as_slice();
        let mut offset = 0usize;
        while offset < raw.len() && !stdin_stop.load(Ordering::SeqCst) {
            let end = (offset + 8192).min(raw.len());
            match stdin.write(&raw[offset..end]) {
                Ok(0) => break,
                Ok(n) => offset += n,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = stdin.flush();
        drop(stdin);
        drop(stdin_config);
    });

    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        while let Ok(n) = stderr.read(&mut tmp) {
            if n == 0 {
                break;
            }
            let space = MAX_ERROR_BODY_BYTES.saturating_sub(buf.len());
            if space > 0 {
                buf.extend_from_slice(&tmp[..n.min(space)]);
            }
        }
        buf
    });

    let (stdout_tx, stdout_rx) =
        mpsc::sync_channel::<std::io::Result<Vec<u8>>>(TRANSPORT_CHANNEL_CAPACITY);
    let stdout_stop = Arc::clone(&curl_stop);
    let stdout_handle = thread::spawn(move || {
        let mut tmp = [0u8; 4096];
        loop {
            if stdout_stop.load(Ordering::SeqCst) {
                break;
            }
            match stdout.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    let mut pending = Ok(tmp[..n].to_vec());
                    loop {
                        match stdout_tx.try_send(pending) {
                            Ok(()) => break,
                            Err(mpsc::TrySendError::Disconnected(_)) => return,
                            Err(mpsc::TrySendError::Full(returned)) => {
                                if stdout_stop.load(Ordering::SeqCst) {
                                    return;
                                }
                                pending = returned;
                                thread::sleep(BACKPRESSURE_RETRY_SLICE);
                            }
                        }
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    let _ = stdout_tx.try_send(Err(err));
                    break;
                }
            }
        }
    });

    let mut last_activity = Instant::now();
    let mut header_buf = Vec::with_capacity(1024);
    let mut parsed_head: Option<ParsedHttpHead> = None;
    let mut received_body_bytes: usize = 0;
    let mut error_body = Vec::new();
    let mut early_failure: Option<TransportEvent> = None;

    loop {
        if params.should_stop() {
            early_failure = Some(TransportEvent::Cancelled);
            break;
        }
        if last_activity.elapsed() >= params.idle_timeout {
            early_failure = Some(TransportEvent::Failed(Box::new(make_retryable_io_error(
                format!(
                    "AI HTTPS 流式响应空闲超时（{}ms 内无新数据）",
                    params.idle_timeout.as_millis()
                ),
            ))));
            break;
        }

        let wait_step = POLL_SLICE.min(params.idle_timeout.max(Duration::from_millis(1)));
        match stdout_rx.recv_timeout(wait_step) {
            Ok(Ok(bytes)) => {
                last_activity = Instant::now();
                if let Some(head) = parsed_head.as_ref() {
                    if (200..300).contains(&head.status_code) {
                        received_body_bytes = received_body_bytes.saturating_add(bytes.len());
                        if !send_transport_event(tx, params, TransportEvent::Bytes(bytes)) {
                            early_failure = Some(TransportEvent::Cancelled);
                            break;
                        }
                        last_activity = Instant::now();
                    } else {
                        let space = MAX_ERROR_BODY_BYTES.saturating_sub(error_body.len());
                        error_body.extend_from_slice(&bytes[..bytes.len().min(space)]);
                        if error_body.len() >= MAX_ERROR_BODY_BYTES {
                            break;
                        }
                    }
                } else {
                    header_buf.extend_from_slice(&bytes);
                    match try_extract_http_head(&mut header_buf, true) {
                        Ok(Some(head)) => {
                            let is_ok = (200..300).contains(&head.status_code);
                            let framing_delimited =
                                head.is_chunked || head.content_length.is_some();
                            parsed_head = Some(head);
                            if is_ok
                                && !send_transport_event(
                                    tx,
                                    params,
                                    TransportEvent::Head { framing_delimited },
                                )
                            {
                                early_failure = Some(TransportEvent::Cancelled);
                                break;
                            }
                            if !header_buf.is_empty() {
                                let leftover = std::mem::take(&mut header_buf);
                                if is_ok {
                                    received_body_bytes =
                                        received_body_bytes.saturating_add(leftover.len());
                                    if !send_transport_event(
                                        tx,
                                        params,
                                        TransportEvent::Bytes(leftover),
                                    ) {
                                        early_failure = Some(TransportEvent::Cancelled);
                                        break;
                                    }
                                    last_activity = Instant::now();
                                } else {
                                    let space =
                                        MAX_ERROR_BODY_BYTES.saturating_sub(error_body.len());
                                    error_body
                                        .extend_from_slice(&leftover[..leftover.len().min(space)]);
                                    if error_body.len() >= MAX_ERROR_BODY_BYTES {
                                        break;
                                    }
                                }
                            }
                        }
                        Ok(None) => continue,
                        Err(err) => {
                            early_failure = Some(TransportEvent::Failed(Box::new(err)));
                            break;
                        }
                    }
                }
            }
            Ok(Err(err)) => {
                early_failure = Some(TransportEvent::Failed(Box::new(make_retryable_io_error(
                    format!("读取 curl HTTPS 响应失败: {err}"),
                ))));
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    if let Some(event) = early_failure {
        curl_stop.store(true, Ordering::SeqCst);
        drop(stdout_rx);
        let _ = child.kill();
        let _ = child.wait();
        let _ = stdin_handle.join();
        let _ = stdout_handle.join();
        let _ = stderr_handle.join();
        let _ = send_transport_event(tx, params, event);
        return;
    }

    if let Some(head) = parsed_head
        .as_ref()
        .filter(|h| !(200..300).contains(&h.status_code))
    {
        curl_stop.store(true, Ordering::SeqCst);
        drop(stdout_rx);
        let _ = child.kill();
        let _ = child.wait();
        let _ = stdin_handle.join();
        let _ = stdout_handle.join();
        let _ = stderr_handle.join();
        let app_err = map_http_error_status(
            head.status_code,
            &head.status_reason,
            &error_body,
            params.secret.expose_secret(),
        );
        let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(app_err)));
        return;
    }

    drop(stdout_rx);
    let exit_status = child.wait();
    curl_stop.store(true, Ordering::SeqCst);
    let _ = stdin_handle.join();
    let _ = stdout_handle.join();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    if params.should_stop() {
        let _ = send_transport_event(tx, params, TransportEvent::Cancelled);
        return;
    }

    match (parsed_head, exit_status) {
        (Some(head), Ok(status)) if (200..300).contains(&head.status_code) && status.success() => {
            if !head.has_content_encoding
                && head
                    .content_length
                    .is_some_and(|expected| received_body_bytes < expected)
            {
                let _ = send_transport_event(
                    tx,
                    params,
                    TransportEvent::Failed(Box::new(make_retryable_io_error(
                        "AI HTTPS 响应体在 EOF 前未收齐声明的 Content-Length 字节",
                    ))),
                );
            } else {
                let _ = send_transport_event(tx, params, TransportEvent::Eof);
            }
        }
        (Some(head), _) if !(200..300).contains(&head.status_code) => {
            let app_err = map_http_error_status(
                head.status_code,
                &head.status_reason,
                &error_body,
                params.secret.expose_secret(),
            );
            let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(app_err)));
        }
        (_, Ok(status)) => {
            let stderr_text = String::from_utf8_lossy(&stderr_bytes);
            let cleaned = scrub_text(stderr_text.trim(), &[params.secret.expose_secret()]);
            let code = status.code().unwrap_or(-1);
            let message = if code == 28 {
                format!("AI HTTPS 请求连接或传输超时: {cleaned}")
            } else if cleaned.is_empty() {
                format!("AI HTTPS 请求失败（curl 退出码 {code}）")
            } else {
                format!("AI HTTPS 请求失败（curl 退出码 {code}）：{cleaned}")
            };
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(make_retryable_io_error(message))),
            );
        }
        (_, Err(err)) => {
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                    "等待 curl HTTPS 进程结束失败: {err}"
                )))),
            );
        }
    }
}
