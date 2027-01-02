use super::*;
impl RepoHandle {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_write_core<T, R, F, Fut, P, PFut>(
        &self,
        request: WriteOpRequest,
        session_token: Option<&RepoSessionToken>,
        cancel: Option<&CancellationToken>,
        short_circuit_if_already_cancelled: bool,
        allow_rescan_error_in_post_publish: bool,
        write_op: F,
        post_publish: P,
        post_sync_scan_hook: Option<PostScanHook>,
        post_rescan_hook: Option<PostScanHook>,
    ) -> Result<WriteOpOutcome<R>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
        P: FnOnce(T, RepoSnapshot, Option<AppError>) -> PFut,
        PFut: Future<Output = Result<(R, RepoSnapshot), AppError>>,
    {
        if request.operation_id.trim().is_empty() {
            return Err(AppError::invalid_input(
                "Write operation_id must not be empty",
            ));
        }

        // 入队计数前先拦截已关闭旧会话或需要短路的提前取消，避免无效旧会话拉高 active_write_count
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                self.check_pre_write_cancel_or_session(
                    &request.operation_id,
                    Some(tok),
                    cancel,
                    &format!("写操作 '{}' 在入队前已取消", request.operation_id),
                )?;
            }
        }
        if short_circuit_if_already_cancelled && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "写操作在进入写队列前已取消",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        let _active_counter =
            ActiveWriteCounterGuard::enter(Arc::clone(&self.coordinator.active_write_count));
        let (_write_guard, waited_in_queue) = self
            .acquire_write_mutex_cancellable(
                &request.operation_id,
                session_token,
                cancel,
                short_circuit_if_already_cancelled,
            )
            .await?;

        // 拿锁后优先复核会话归属与取消态，避免排队期间被取消或关仓的操作继续执行或误报 StaleState
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                self.check_pre_write_cancel_or_session(
                    &request.operation_id,
                    Some(tok),
                    cancel,
                    &format!("写操作 '{}' 在获取写锁后已取消", request.operation_id),
                )?;
            }
        }
        if (waited_in_queue || short_circuit_if_already_cancelled)
            && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "写操作在获取写锁后、执行前已取消",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        // 1. 写前队列内重验：先检查是否需要恢复，并采集缓存中的 HEAD 与 Index 指纹
        let (
            cached_state,
            cached_index,
            cached_head_kind,
            cached_head_branch,
            cached_head_oid,
            cached_fp,
        ) = {
            let guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                return Err(build_recovery_required_error(
                    &guard.recovery,
                    &request.operation_id,
                    guard.state_version,
                    guard.index_version,
                ));
            }
            (
                guard.state_version,
                guard.index_version,
                guard.latest_snapshot.head_kind,
                guard.latest_snapshot.head_branch.clone(),
                guard.latest_snapshot.head_oid.clone(),
                guard.latest_index_fingerprint.clone(),
            )
        };

        // 实时重验仓库规范身份 + 磁盘实际 HEAD + 磁盘实际 Index 内容指纹
        let expected_canonical = self.canonical_paths();
        let expected_repo_id = self.repo_id.clone();
        let op_id_for_check = request.operation_id.clone();
        let (disk_index_fp, disk_head) = tokio::task::spawn_blocking(move || {
            verify_live_worktree_identity_sync(
                &expected_canonical,
                &expected_repo_id,
                Some(op_id_for_check),
                Some((cached_state, cached_index)),
            )?;
            let disk_index_fp = compute_index_fingerprint(&expected_canonical.git_dir)?;
            let disk_head =
                probe_disk_head_fast(&expected_canonical.git_dir, &expected_canonical.common_dir)?;
            Ok::<(IndexFingerprint, DiskHeadProbe), AppError>((disk_index_fp, disk_head))
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining pre-write repository verification task: {err}"
            ))
        })??;

        let external_index_changed = !disk_index_fp.content_equals(&cached_fp);
        let external_head_changed = match disk_head {
            DiskHeadProbe::Resolved(kind, branch, oid) => {
                kind != cached_head_kind || branch != cached_head_branch || oid != cached_head_oid
            }
            DiskHeadProbe::NeedsFullScan => true,
        };

        if external_index_changed || external_head_changed {
            self.sync_disk_state_before_write(
                &request.operation_id,
                &request.extra_git_env_overrides,
                cancel,
                post_sync_scan_hook,
            )
            .await?;
        }

        // 盘面预同步完成后再次优先核对会话归属与取消态，杜绝取消与 StaleState 竞争矛盾
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                self.check_pre_write_cancel_or_session(
                    &request.operation_id,
                    Some(tok),
                    cancel,
                    &format!("写操作 '{}' 在写前状态校验期间已取消", request.operation_id),
                )?;
            }
        }
        if (waited_in_queue || short_circuit_if_already_cancelled)
            && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "写操作在写前状态校验期间已取消",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        let cancelled_before_entry = cancel.is_some_and(CancellationToken::is_cancelled);

        // 2. 快速校验乐观预期版本（取消态优先于 StaleState；非取消态在外部锁检测前提前拦截明显过期版本）
        let (pre_lock_state, pre_lock_index) = {
            let guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                return Err(build_recovery_required_error(
                    &guard.recovery,
                    &request.operation_id,
                    guard.state_version,
                    guard.index_version,
                ));
            }
            if !cancelled_before_entry {
                validate_expected_versions(&request, guard.state_version, guard.index_version)?;
            }
            (guard.state_version, guard.index_version)
        };

        // 3. 外部 index.lock 检测：存在时原样保留绝不删除，返回可重试的 ExternalLock 错误
        if !cancelled_before_entry {
            let index_lock_path = self.canonical_git_dir.join("index.lock");
            if fs::symlink_metadata(&index_lock_path).is_ok() {
                let lock_path_str = index_lock_path.to_string_lossy().into_owned();
                let msg = format!(
                    "External Git index lock at '{lock_path_str}'; refusing to write or remove it"
                );
                let mut err = AppError::external_lock(msg, Some(lock_path_str))
                    .with_latest_versions(Some(pre_lock_state), Some(pre_lock_index));
                err.operation_id = Some(request.operation_id);
                return Err(err);
            }
        }

        // 4. 严格遵循全局统一锁序 `session -> state`（P1-R9-01）：先锁 `session` 校验会话令牌，再锁 `state` 原子完成
        //    `needs_recovery` 复核、预期版本校验与进入写代际，严禁在持有 `state` 锁时调用 `is_session_token_current` 形成反向锁序死锁。
        let (mut epoch_guard, base_state, base_index, entered_epoch, entered_read_seq) = {
            let session_guard = session_token.map(|_| self.lock_session());
            if let (Some(tok), Some(current_session)) = (session_token, session_guard.as_ref()) {
                let token_current = !tok.is_closed()
                    && tok.repo_id() == self.repo_id
                    && current_session.is_active()
                    && current_session.session_generation() == tok.session_generation();
                if !token_current {
                    drop(session_guard);
                    let (cur_state, cur_index) = self.current_versions();
                    if cancel.is_some_and(CancellationToken::is_cancelled) {
                        return Err(AppError::cancelled(
                            Some(request.operation_id),
                            "写操作在进入写临界区前已取消",
                            Some(cur_state),
                            Some(cur_index),
                        ));
                    }
                    return Err(AppError::stale_state(
                        format!(
                            "仓库会话 '{}'（代次 {}）在进入写临界区前已关闭",
                            self.repo_id,
                            tok.session_generation()
                        ),
                        Some(request.operation_id),
                        Some(cur_state),
                        Some(cur_index),
                    ));
                }
            }

            let mut guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                return Err(build_recovery_required_error(
                    &guard.recovery,
                    &request.operation_id,
                    guard.state_version,
                    guard.index_version,
                ));
            }
            if !cancel.is_some_and(CancellationToken::is_cancelled) {
                validate_expected_versions(&request, guard.state_version, guard.index_version)?;
            }

            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            let entered_epoch = guard.publish_epoch;
            guard.active_write_epoch = Some(entered_epoch);

            let base_state = guard.state_version;
            let base_index = guard.index_version;
            let entered_read_seq = guard.next_read_seq;
            let epoch_guard = ActiveWriteEpochGuard {
                state: &self.state,
                coordinator: &self.coordinator,
                operation_id: request.operation_id.clone(),
                disarmed: false,
            };
            drop(guard);
            drop(session_guard);
            (
                epoch_guard,
                base_state,
                base_index,
                entered_epoch,
                entered_read_seq,
            )
        };
        self.coordinator.sync_watermarks(
            base_state,
            base_index,
            entered_epoch,
            entered_read_seq,
            None,
        );

        // 5. 写前取消检测或执行异步写任务
        let write_result: Result<T, AppError> =
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                let msg = format!(
                    "Write operation '{}' was cancelled before execution",
                    request.operation_id
                );
                Err(AppError::cancelled(
                    Some(request.operation_id.clone()),
                    msg,
                    None,
                    None,
                ))
            } else if session_token.is_some_and(|tok| !self.is_session_token_current(tok)) {
                Err(AppError::stale_state(
                    format!(
                        "仓库会话 '{}' 在写操作 '{}' 启动前已关闭",
                        self.repo_id, request.operation_id
                    ),
                    Some(request.operation_id.clone()),
                    None,
                    None,
                ))
            } else {
                // 注意：request.extra_git_env_overrides 专用于写前盘面同步与写后公共重扫（例如本地撤销禁用外部过滤器），
                // 不注入 WriteContext::git_env_overrides，以免屏蔽写锁内对真实仓库过滤器配置的只读探测（R2-15 / R3-11）。
                let ctx = WriteContext {
                    repo_id: self.repo_id.clone(),
                    operation_id: request.operation_id.clone(),
                    worktree_root: self.canonical_worktree_root.clone(),
                    git_dir: self.canonical_git_dir.clone(),
                    common_dir: self.canonical_common_dir.clone(),
                    is_linked_worktree: self.is_linked_worktree,
                    env_state: self.env_state.clone(),
                    git_env_overrides: self.git_env_overrides(),
                    cancel: cancel.cloned(),
                    base_state_version: base_state,
                    base_index_version: base_index,
                };
                write_op(ctx).await
            };

        // 6. 三种终态（成功 / 失败 / 取消）一律在释放写锁前校验身份并强制重读真实 HEAD / Index
        //    注意：终态重读不透传 cancel，确保即使写操作被取消也必定完成权威重扫与版本推进；
        //    P1-02：重扫完成后、发布快照前再次执行实时规范身份复核，严禁将漂移快照写入缓存并广播。
        let rescan_result = match self
            .verify_live_worktree_identity_async(Some(request.operation_id.clone()))
            .await
        {
            Ok(()) => {
                let expected_identity = self.frozen_identity();
                let mut extra_envs = self.git_env_overrides();
                extra_envs.extend(request.extra_git_env_overrides.iter().cloned());
                match scan_repo_snapshot_with_expected_identity_and_envs(
                    &self.repo_id,
                    &self.canonical_worktree_root,
                    Some(&expected_identity),
                    base_state.saturating_add(1),
                    base_index,
                    &self.env_state,
                    &extra_envs,
                    None,
                )
                .await
                {
                    Ok(scan) => {
                        match self.verify_scan_identity(&scan, Some(request.operation_id.clone())) {
                            Ok(()) => {
                                let hook_res = if let Some(hook) = post_rescan_hook {
                                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                                        AppError::internal_error(format!(
                                            "Failed joining post-write rescan test hook: {err}"
                                        ))
                                    })
                                } else {
                                    Ok(())
                                };
                                match hook_res {
                                    Ok(()) => self
                                        .verify_live_worktree_identity_async(Some(
                                            request.operation_id.clone(),
                                        ))
                                        .await
                                        .map(|()| scan),
                                    Err(hook_err) => Err(hook_err),
                                }
                            }
                            Err(identity_err) => Err(identity_err),
                        }
                    }
                    Err(scan_err) => Err(scan_err),
                }
            }
            Err(identity_err) => Err(identity_err),
        };

        match rescan_result {
            Ok(scan) => {
                let latest_snapshot =
                    self.publish_forced_rescan_inner(scan, None, Some(&mut epoch_guard));
                let latest_state = latest_snapshot.state_version;
                let latest_index = latest_snapshot.index_version;
                match write_result {
                    Ok(value) => {
                        let (final_value, final_snapshot) =
                            post_publish(value, latest_snapshot, None).await?;
                        // W3A-R3-P1-05：最终交付前兜底复核不可变会话令牌，绝不向已关闭/已换代会话返回过期成功快照
                        if let Some(tok) = session_token {
                            if tok.is_closed() || !self.is_session_token_current(tok) {
                                let (cur_state, cur_index) = self.current_versions();
                                return Err(AppError::stale_state(
                                    format!(
                                        "写操作 '{}' 已完成，但仓库会话 '{}'（代次 {}）在交付响应前已关闭，已拒绝返回过期仓库快照",
                                        request.operation_id,
                                        self.repo_id,
                                        tok.session_generation()
                                    ),
                                    Some(request.operation_id),
                                    Some(cur_state),
                                    Some(cur_index),
                                )
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "session_closed_after_write_completed",
                                    "sessionClosed": true,
                                    "staleSessionToken": true,
                                    "sessionGeneration": tok.session_generation(),
                                    "writeCompleted": true,
                                    "autoRetryAllowed": false,
                                    "snapshotStateVersion": final_snapshot.state_version,
                                    "snapshotIndexVersion": final_snapshot.index_version,
                                })));
                            }
                        }
                        Ok(WriteOpOutcome {
                            value: final_value,
                            snapshot: final_snapshot,
                        })
                    }
                    Err(mut err) => {
                        // R3-09：凡明确标明 writeSucceeded=true 的错误返回（如 post-checkout Hook 失败），
                        // 写锁内兜底确保该仓旧撤销栈失效，绝不保留早于本次已生效写入的陈旧栈顶
                        let write_succeeded = err
                            .details
                            .as_ref()
                            .and_then(|d| d.get("writeSucceeded"))
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        if write_succeeded
                            && self
                                .undo_stack()
                                .get_repo_state(
                                    &self.repo_id,
                                    &self.canonical_git_dir,
                                    self.physical_identity(),
                                )
                                .can_undo
                        {
                            self.undo_stack().record_skipped_reason(
                                &self.canonical_git_dir,
                                self.physical_identity(),
                                "写操作已生效但后置步骤（如 Hook）返回失败，已清理过期撤销栈顶"
                                    .to_string(),
                            );
                        }
                        if err.operation_id.is_none() {
                            err.operation_id = Some(request.operation_id);
                        }
                        // W3A-R3-P1-08：若主写因已启动子进程异常退出返回结果不确定性，同时权威重扫已成功，则补充明确的重扫成功状态
                        let is_uncertain = err
                            .details
                            .as_ref()
                            .and_then(|d| d.get("writeOutcomeUncertain"))
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        if is_uncertain {
                            let obj = match err
                                .details
                                .as_mut()
                                .and_then(serde_json::Value::as_object_mut)
                            {
                                Some(existing) => existing,
                                None => {
                                    err.details = Some(serde_json::json!({}));
                                    err.details
                                        .as_mut()
                                        .and_then(serde_json::Value::as_object_mut)
                                        .expect("initialized json object")
                                }
                            };
                            obj.entry("rescanSucceeded".to_string())
                                .or_insert(serde_json::Value::Bool(true));
                            obj.entry("needsRecovery".to_string())
                                .or_insert(serde_json::Value::Bool(false));
                            obj.entry("rescanHeadOid".to_string())
                                .or_insert_with(|| serde_json::json!(latest_snapshot.head_oid));
                            obj.entry("rescanOperationKind".to_string())
                                .or_insert_with(|| serde_json::json!(latest_snapshot.operation_kind));
                            obj.entry("rescanConflictCount".to_string())
                                .or_insert_with(|| serde_json::json!(latest_snapshot.conflict_count));
                        }
                        Err(err.with_latest_versions(Some(latest_state), Some(latest_index)))
                    }
                }
            }
            Err(rescan_err) => {
                let primary_err = write_result.as_ref().err();
                let (fb_state, fb_index) = self.mark_rescan_failure(
                    &request.operation_id,
                    primary_err,
                    &rescan_err,
                    &mut epoch_guard,
                );
                match write_result {
                    Ok(value) if allow_rescan_error_in_post_publish => {
                        let fallback_snapshot = self.latest_snapshot();
                        let rescan_code_str = format!("{:?}", rescan_err.code);
                        let rescan_msg = sanitize_diagnostic(&rescan_err.message);
                        let rescan_details = rescan_err.details.clone();
                        match post_publish(value, fallback_snapshot, Some(rescan_err)).await {
                            Ok((final_value, final_snapshot)) => {
                                if let Some(tok) = session_token {
                                    if tok.is_closed() || !self.is_session_token_current(tok) {
                                        let (cur_state, cur_index) = self.current_versions();
                                        return Err(AppError::stale_state(
                                            format!(
                                                "写操作 '{}' 已完成（且写后重扫失败），但仓库会话 '{}'（代次 {}）在交付前已关闭，已拒绝返回过期仓库快照",
                                                request.operation_id,
                                                self.repo_id,
                                                tok.session_generation()
                                            ),
                                            Some(request.operation_id),
                                            Some(cur_state),
                                            Some(cur_index),
                                        )
                                        .with_sanitized_details(serde_json::json!({
                                            "reason": "session_closed_after_write_completed",
                                            "sessionClosed": true,
                                            "staleSessionToken": true,
                                            "sessionGeneration": tok.session_generation(),
                                            "writeCompleted": true,
                                            "refreshFailed": true,
                                            "needsRecovery": self.needs_recovery(),
                                            "rescanError": rescan_msg,
                                            "rescanErrorCode": rescan_code_str,
                                            "autoRetryAllowed": false,
                                        })));
                                    }
                                }
                                Ok(WriteOpOutcome {
                                    value: final_value,
                                    snapshot: final_snapshot,
                                })
                            }
                            Err(mut post_err) => {
                                // I-R2-P1-03 / D-R2-P1-04：post_publish 返回错误时必须完整保留重扫恢复标记、最新版本号与重扫错误诊断，绝不吞掉恢复上下文
                                if post_err.operation_id.is_none() {
                                    post_err.operation_id = Some(request.operation_id);
                                }
                                if post_err.latest_state_version.is_none() {
                                    post_err.latest_state_version = Some(fb_state);
                                }
                                if post_err.latest_index_version.is_none() {
                                    post_err.latest_index_version = Some(fb_index);
                                }
                                if self.needs_recovery() {
                                    let obj = match post_err
                                        .details
                                        .as_mut()
                                        .and_then(serde_json::Value::as_object_mut)
                                    {
                                        Some(existing) => existing,
                                        None => {
                                            post_err.details = Some(serde_json::json!({}));
                                            post_err
                                                .details
                                                .as_mut()
                                                .and_then(serde_json::Value::as_object_mut)
                                                .expect("initialized json object")
                                        }
                                    };
                                    obj.entry("needsRecovery".to_string())
                                        .or_insert(serde_json::Value::Bool(true));
                                    obj.entry("rescanError".to_string())
                                        .or_insert(serde_json::Value::String(rescan_msg));
                                    obj.entry("rescanErrorCode".to_string())
                                        .or_insert(serde_json::Value::String(rescan_code_str));
                                    if let Some(rd) = rescan_details {
                                        obj.entry("rescanDetails".to_string()).or_insert(rd);
                                    }
                                }
                                Err(post_err)
                            }
                        }
                    }
                    Ok(_) => Err(build_rescan_failure_error(
                        request.operation_id,
                        None,
                        rescan_err,
                        fb_state,
                        fb_index,
                    )),
                    Err(primary_err) => {
                        // R3-09：主错误已标明 writeSucceeded=true 且写后重扫失败时，同样兜底使旧撤销栈失效
                        let write_succeeded = primary_err
                            .details
                            .as_ref()
                            .and_then(|d| d.get("writeSucceeded"))
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        if write_succeeded
                            && self
                                .undo_stack()
                                .get_repo_state(
                                    &self.repo_id,
                                    &self.canonical_git_dir,
                                    self.physical_identity(),
                                )
                                .can_undo
                        {
                            self.undo_stack().record_skipped_reason(
                                &self.canonical_git_dir,
                                self.physical_identity(),
                                "写操作已生效但后置步骤与写后重扫均失败，已清理过期撤销栈顶"
                                    .to_string(),
                            );
                        }
                        Err(build_rescan_failure_error(
                            request.operation_id,
                            Some(primary_err),
                            rescan_err,
                            fb_state,
                            fb_index,
                        ))
                    }
                }
            }
        }
    }
}
