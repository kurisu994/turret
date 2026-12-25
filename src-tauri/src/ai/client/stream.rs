use super::*;

/// 在读取密钥与建立网络前严格校验请求身份与冻结上下文绑定一致性（P1-15）
fn validate_identity_and_context(
    identity: &AiStreamIdentity,
    context: &AiCommitContext,
    state_version: u64,
) -> Result<(), AppError> {
    if identity.repo_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "AI 流式请求身份必须包含非空的 repo_id",
        ));
    }
    if context.snapshot_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "AI 提交上下文必须包含非空的 snapshot_id",
        ));
    }
    if context.prompt_text.trim().is_empty() {
        return Err(AppError::invalid_input(
            "AI 提交上下文 prompt_text 不能为空",
        ));
    }
    if identity.index_version != context.index_version {
        return Err(AppError::stale_state(
            format!(
                "AI 请求身份 index_version ({}) 与冻结上下文 index_version ({}) 不一致",
                identity.index_version, context.index_version
            ),
            Some(identity.operation_id.clone()),
            Some(state_version),
            Some(context.index_version),
        ));
    }
    Ok(())
}

fn finish_as_cancelled<F>(
    cancel: &AiCancelHandle,
    emitter: &mut StreamFrameEmitter<F>,
    operation_id: &str,
    message: &str,
) -> AppError
where
    F: FnMut(IpcStreamFrame),
{
    cancel.commit_cancelled_terminal();
    emitter.emit_cancelled();
    make_cancelled_error(operation_id, message)
}

fn finish_as_failed_or_cancelled<F>(
    cancel: &AiCancelHandle,
    emitter: &mut StreamFrameEmitter<F>,
    error: AppError,
    known_secrets: &[&str],
    operation_id: &str,
) -> AppError
where
    F: FnMut(IpcStreamFrame),
{
    if cancel.try_claim_terminal_for_runner().is_ok() {
        let cleaned = scrub_app_error(error, known_secrets, operation_id);
        emitter.emit_failed(cleaned.clone());
        cancel.mark_terminal();
        cleaned
    } else {
        finish_as_cancelled(
            cancel,
            emitter,
            operation_id,
            "AI Commit Message 生成已取消",
        )
    }
}

/// 发起 OpenAI 兼容 SSE 流式 Commit Message 生成请求
///
/// 安全与协议保障：
/// - 身份（`request_id`、`operation_id`）为空时直接返回 `Err(AppError::invalid_input(...))` 且零帧发射；
/// - 调用钥匙串前强绑定校验 `repo_id`、`snapshot_id`、`prompt_text` 与 `identity.index_version == context.index_version`，错配立即发唯一 `Failed` 且零密钥读取、零网络请求；
/// - 读取凭据处强制要求「存在有效且与目标端点一致的密钥绑定」（R2-NEW-P0-01），未绑定（`ai_endpoint_binding_missing`）或端点不匹配（`ai_endpoint_binding_mismatch`）立即发唯一 `Failed` 且零密钥读取、零网络请求；
/// - 全程经 `StreamSecretGuard` 跨分片拦截当前 API 密钥及其常见编码形态，零明文密钥回传前端；
/// - 通过单一 `AtomicU8` 状态机（`Running=0 / Finalizing=1 / Terminal=2`）对 `Cancel / Complete / Fail` 执行 `compare_exchange` 原子裁决；
/// - 严格校验 HTTP `Content-Length` / `chunked` 0 长度终结块、WHATWG SSE 空行边界及非空 `subject`，并在有界缓冲与有界通道（64）超限时立即断连。
pub async fn stream_commit_message<F>(
    config: &AiClientConfig,
    identity: &AiStreamIdentity,
    context: &AiCommitContext,
    keychain: &KeychainManager,
    cancel: AiCancelHandle,
    state_version: u64,
    on_frame: F,
) -> Result<AiGenerationResult, AppError>
where
    F: FnMut(IpcStreamFrame) + Send,
{
    if identity.request_id.trim().is_empty() || identity.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "AI 流式请求身份必须包含非空的 request_id 与 operation_id",
        ));
    }

    let mut emitter = StreamFrameEmitter::new(
        identity.request_id.clone(),
        identity.operation_id.clone(),
        on_frame,
    );

    if cancel.has_cancel_won() {
        return Err(finish_as_cancelled(
            &cancel,
            &mut emitter,
            &identity.operation_id,
            "AI Commit Message 生成在发起前已取消",
        ));
    }

    if let Err(err) = validate_identity_and_context(identity, context, state_version) {
        return Err(finish_as_failed_or_cancelled(
            &cancel,
            &mut emitter,
            err,
            &[],
            &identity.operation_id,
        ));
    }

    if let Err(err) = config.validate() {
        return Err(finish_as_failed_or_cancelled(
            &cancel,
            &mut emitter,
            err,
            &[],
            &identity.operation_id,
        ));
    }

    let endpoint =
        match parse_and_normalize_endpoint(&config.base_url, config.allow_insecure_remote_http) {
            Ok(ep) => ep,
            Err(err) => {
                return Err(finish_as_failed_or_cancelled(
                    &cancel,
                    &mut emitter,
                    err,
                    &[],
                    &identity.operation_id,
                ));
            }
        };

    if cancel.has_cancel_won() {
        return Err(finish_as_cancelled(
            &cancel,
            &mut emitter,
            &identity.operation_id,
            "AI Commit Message 生成在读取密钥前已取消",
        ));
    }

    let secret = match keychain.resolve_api_key_for_endpoint_with_options(
        &config.keychain_account,
        &config.base_url,
        config.allow_insecure_remote_http,
    ) {
        Ok(sec) => Arc::new(sec),
        Err(err) => {
            return Err(finish_as_failed_or_cancelled(
                &cancel,
                &mut emitter,
                err,
                &[],
                &identity.operation_id,
            ));
        }
    };

    if cancel.has_cancel_won() {
        return Err(finish_as_cancelled(
            &cancel,
            &mut emitter,
            &identity.operation_id,
            "AI Commit Message 生成在建立连接前已取消",
        ));
    }

    let body = match build_chat_completions_body(config, context) {
        Ok(bytes) => bytes,
        Err(err) => {
            return Err(finish_as_failed_or_cancelled(
                &cancel,
                &mut emitter,
                err,
                &[secret.expose_secret()],
                &identity.operation_id,
            ));
        }
    };

    let internal_stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<TransportEvent>(TRANSPORT_CHANNEL_CAPACITY);

    let transport_params = TransportParams {
        endpoint,
        body,
        secret: Arc::clone(&secret),
        connect_timeout: Duration::from_millis(config.connect_timeout_ms),
        idle_timeout: Duration::from_millis(config.idle_timeout_ms),
        cancel: cancel.clone(),
        internal_stop: Arc::clone(&internal_stop),
    };

    let blocking_handle = tokio::task::spawn_blocking(move || {
        run_transport_blocking(&transport_params, &tx);
    });

    enum LoopOutcome {
        Completed,
        Cancelled,
        Failed(Box<AppError>),
    }

    let mut decoder = SseIncrementalDecoder::new();
    let mut secret_guard = StreamSecretGuard::new(secret.expose_secret());
    let mut raw_text = String::new();
    let mut total_decoded_bytes: usize = 0;
    let mut framing_delimited = false;
    let mut outcome: Option<LoopOutcome> = None;

    'receive: loop {
        if cancel.has_cancel_won() {
            internal_stop.store(true, Ordering::SeqCst);
            outcome = Some(LoopOutcome::Cancelled);
            break 'receive;
        }

        match rx.try_recv() {
            Ok(TransportEvent::Head {
                framing_delimited: delimited,
            }) => {
                framing_delimited = delimited;
            }
            Ok(TransportEvent::Bytes(bytes)) => {
                if cancel.has_cancel_won() {
                    internal_stop.store(true, Ordering::SeqCst);
                    outcome = Some(LoopOutcome::Cancelled);
                    break 'receive;
                }
                match decoder.feed_bytes(&bytes) {
                    Ok(chunks) => {
                        for chunk in chunks {
                            if cancel.has_cancel_won() {
                                internal_stop.store(true, Ordering::SeqCst);
                                outcome = Some(LoopOutcome::Cancelled);
                                break 'receive;
                            }
                            total_decoded_bytes = total_decoded_bytes.saturating_add(chunk.len());
                            if total_decoded_bytes > MAX_ACCUMULATED_RESPONSE_BYTES {
                                secret_guard.clear();
                                zeroize_string(&mut raw_text);
                                internal_stop.store(true, Ordering::SeqCst);
                                outcome = Some(LoopOutcome::Failed(Box::new(AppError::io_error(
                                    format!(
                                        "AI 流式响应累计正文超过上限（{MAX_ACCUMULATED_RESPONSE_BYTES} 字节）"
                                    ),
                                ))));
                                break 'receive;
                            }
                            match secret_guard.push(&chunk) {
                                Ok(Some(safe_chunk)) => {
                                    raw_text.push_str(&safe_chunk);
                                    emitter.emit_delta(safe_chunk);
                                    if cancel.has_cancel_won() {
                                        internal_stop.store(true, Ordering::SeqCst);
                                        outcome = Some(LoopOutcome::Cancelled);
                                        break 'receive;
                                    }
                                }
                                Ok(None) => {}
                                Err(()) => {
                                    secret_guard.clear();
                                    zeroize_string(&mut raw_text);
                                    internal_stop.store(true, Ordering::SeqCst);
                                    outcome = Some(LoopOutcome::Failed(Box::new(
                                        make_secret_leak_blocked_error(&identity.operation_id),
                                    )));
                                    break 'receive;
                                }
                            }
                        }
                        if decoder.is_done() && !framing_delimited {
                            internal_stop.store(true, Ordering::SeqCst);
                            outcome = Some(LoopOutcome::Completed);
                            break 'receive;
                        }
                    }
                    Err(err) => {
                        secret_guard.clear();
                        zeroize_string(&mut raw_text);
                        internal_stop.store(true, Ordering::SeqCst);
                        outcome = Some(LoopOutcome::Failed(Box::new(err)));
                        break 'receive;
                    }
                }
            }
            Ok(TransportEvent::Eof) => {
                if cancel.has_cancel_won() {
                    outcome = Some(LoopOutcome::Cancelled);
                } else {
                    match decoder.finish() {
                        Ok(chunks) => {
                            for chunk in chunks {
                                if cancel.has_cancel_won() {
                                    outcome = Some(LoopOutcome::Cancelled);
                                    break 'receive;
                                }
                                total_decoded_bytes =
                                    total_decoded_bytes.saturating_add(chunk.len());
                                if total_decoded_bytes > MAX_ACCUMULATED_RESPONSE_BYTES {
                                    secret_guard.clear();
                                    zeroize_string(&mut raw_text);
                                    outcome = Some(LoopOutcome::Failed(Box::new(
                                        AppError::io_error(format!(
                                            "AI 流式响应累计正文超过上限（{MAX_ACCUMULATED_RESPONSE_BYTES} 字节）"
                                        )),
                                    )));
                                    break 'receive;
                                }
                                match secret_guard.push(&chunk) {
                                    Ok(Some(safe_chunk)) => {
                                        raw_text.push_str(&safe_chunk);
                                        emitter.emit_delta(safe_chunk);
                                        if cancel.has_cancel_won() {
                                            outcome = Some(LoopOutcome::Cancelled);
                                            break 'receive;
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(()) => {
                                        secret_guard.clear();
                                        zeroize_string(&mut raw_text);
                                        outcome = Some(LoopOutcome::Failed(Box::new(
                                            make_secret_leak_blocked_error(&identity.operation_id),
                                        )));
                                        break 'receive;
                                    }
                                }
                            }
                            outcome = Some(LoopOutcome::Completed);
                        }
                        Err(err) => {
                            secret_guard.clear();
                            zeroize_string(&mut raw_text);
                            outcome = Some(LoopOutcome::Failed(Box::new(err)));
                        }
                    }
                }
                break 'receive;
            }
            Ok(TransportEvent::Cancelled) => {
                outcome = Some(LoopOutcome::Cancelled);
                break 'receive;
            }
            Ok(TransportEvent::Failed(err)) => {
                outcome = Some(LoopOutcome::Failed(err));
                break 'receive;
            }
            Err(mpsc::TryRecvError::Empty) => {
                tokio::time::sleep(ASYNC_RECV_POLL_SLICE).await;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                break 'receive;
            }
        }
    }

    // 显式关闭接收端并等待阻塞传输线程彻底释放连接或回收子进程（确保发射终态前零残留资源）
    internal_stop.store(true, Ordering::SeqCst);
    drop(rx);
    let _ = blocking_handle.await;

    let final_outcome = match outcome {
        Some(res) => res,
        None if cancel.has_cancel_won() => LoopOutcome::Cancelled,
        None => LoopOutcome::Failed(Box::new(AppError::internal_error(
            "AI 流式传输任务意外终止且未返回终态",
        ))),
    };

    match final_outcome {
        LoopOutcome::Completed => {
            if cancel.has_cancel_won() {
                secret_guard.clear();
                zeroize_string(&mut raw_text);
                return Err(finish_as_cancelled(
                    &cancel,
                    &mut emitter,
                    &identity.operation_id,
                    "AI Commit Message 生成已取消",
                ));
            }
            match secret_guard.finish() {
                Ok(Some(safe_tail)) => {
                    raw_text.push_str(&safe_tail);
                    emitter.emit_delta(safe_tail);
                    if cancel.has_cancel_won() {
                        zeroize_string(&mut raw_text);
                        return Err(finish_as_cancelled(
                            &cancel,
                            &mut emitter,
                            &identity.operation_id,
                            "AI Commit Message 生成已取消",
                        ));
                    }
                }
                Ok(None) => {}
                Err(()) => {
                    secret_guard.clear();
                    zeroize_string(&mut raw_text);
                    return Err(finish_as_failed_or_cancelled(
                        &cancel,
                        &mut emitter,
                        make_secret_leak_blocked_error(&identity.operation_id),
                        &[secret.expose_secret()],
                        &identity.operation_id,
                    ));
                }
            }

            let parsed = parse_commit_message(&raw_text);
            if raw_text.trim().is_empty() || parsed.subject.trim().is_empty() {
                zeroize_string(&mut raw_text);
                return Err(finish_as_failed_or_cancelled(
                    &cancel,
                    &mut emitter,
                    AppError::io_error("AI 服务返回空正文或缺少有效提交标题 (subject)"),
                    &[secret.expose_secret()],
                    &identity.operation_id,
                ));
            }

            if cancel.try_claim_terminal_for_runner().is_ok() {
                let terminal_frame = emitter.emit_completed(state_version).unwrap_or_else(|| {
                    IpcStreamFrame::Completed {
                        request_id: identity.request_id.clone(),
                        operation_id: identity.operation_id.clone(),
                        seq: emitter.next_seq,
                        state_version,
                    }
                });
                cancel.mark_terminal();
                Ok(AiGenerationResult {
                    raw_text,
                    parsed,
                    terminal_frame,
                })
            } else {
                zeroize_string(&mut raw_text);
                Err(finish_as_cancelled(
                    &cancel,
                    &mut emitter,
                    &identity.operation_id,
                    "AI Commit Message 生成已取消",
                ))
            }
        }
        LoopOutcome::Cancelled => {
            secret_guard.clear();
            zeroize_string(&mut raw_text);
            Err(finish_as_cancelled(
                &cancel,
                &mut emitter,
                &identity.operation_id,
                "AI Commit Message 生成已取消",
            ))
        }
        LoopOutcome::Failed(err) => {
            secret_guard.clear();
            zeroize_string(&mut raw_text);
            Err(finish_as_failed_or_cancelled(
                &cancel,
                &mut emitter,
                *err,
                &[secret.expose_secret()],
                &identity.operation_id,
            ))
        }
    }
}
