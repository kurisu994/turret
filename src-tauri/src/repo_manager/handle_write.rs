use super::*;
impl RepoHandle {
    /// 无宏（零 `tokio::select!`）获取本仓库串行写锁，并在排队等待期间实时响应 `cancel` 与 `session_token` 关闭信号。
    ///
    /// 返回 `(guard, waited_in_queue)`：
    /// - 队列空闲时经 `try_lock()` 立刻获取（`waited_in_queue = false`），保持既有空队列 `execute_write` 预取消强制重扫契约；
    /// - 队列繁忙时在 `std::future::poll_fn` 中同时轮询 `write_mutex.lock()`、`cancel.cancelled()` 与 `session_token.closed()`，
    ///   一旦取消或旧会话关闭则立刻中断排队返回错误，绝不阻塞等待前序写操作或在前序写推进版本后误报 `StaleState`（R1-P1-08 / R1-P1-11）。
    pub(super) async fn acquire_write_mutex_cancellable<'a>(
        &'a self,
        operation_id: &str,
        session_token: Option<&RepoSessionToken>,
        cancel: Option<&CancellationToken>,
        short_circuit_if_already_cancelled: bool,
    ) -> Result<(tokio::sync::MutexGuard<'a, ()>, bool), AppError> {
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                self.check_pre_write_cancel_or_session(
                    operation_id,
                    Some(tok),
                    cancel,
                    &format!("写操作 '{operation_id}' 在进入写队列前已取消"),
                )?;
            }
        }
        if short_circuit_if_already_cancelled && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(operation_id.to_string()),
                format!("写操作 '{operation_id}' 在进入写队列前已取消"),
                Some(cur_state),
                Some(cur_index),
            ));
        }

        if let Ok(guard) = self.coordinator.write_mutex.try_lock() {
            return Ok((guard, false));
        }

        self.check_pre_write_cancel_or_session(
            operation_id,
            session_token,
            cancel,
            &format!("写操作 '{operation_id}' 在排队等待写锁前已取消"),
        )?;

        let mut lock_fut = std::pin::pin!(self.coordinator.write_mutex.lock());
        let mut cancel_fut = std::pin::pin!(async {
            if let Some(tok) = cancel {
                tok.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        });
        let mut session_closed_fut = std::pin::pin!(async {
            if let Some(tok) = session_token {
                tok.closed().await;
            } else {
                std::future::pending::<()>().await;
            }
        });

        let guard = std::future::poll_fn(|cx| {
            if let Err(err) = self.check_pre_write_cancel_or_session(
                operation_id,
                session_token,
                cancel,
                &format!("写操作 '{operation_id}' 在排队等待写锁期间已取消"),
            ) {
                return std::task::Poll::Ready(Err(err));
            }
            if let std::task::Poll::Ready(guard) = lock_fut.as_mut().poll(cx) {
                if let Err(err) = self.check_pre_write_cancel_or_session(
                    operation_id,
                    session_token,
                    cancel,
                    &format!("写操作 '{operation_id}' 在获取写锁瞬间已取消"),
                ) {
                    drop(guard);
                    return std::task::Poll::Ready(Err(err));
                }
                return std::task::Poll::Ready(Ok(guard));
            }
            if cancel.is_some() && cancel_fut.as_mut().poll(cx).is_ready() {
                if let Err(err) = self.check_pre_write_cancel_or_session(
                    operation_id,
                    session_token,
                    cancel,
                    &format!("写操作 '{operation_id}' 在排队等待写锁期间已取消"),
                ) {
                    return std::task::Poll::Ready(Err(err));
                }
            }
            if session_token.is_some() && session_closed_fut.as_mut().poll(cx).is_ready() {
                if let Err(err) = self.check_pre_write_cancel_or_session(
                    operation_id,
                    session_token,
                    cancel,
                    &format!("写操作 '{operation_id}' 在排队等待写锁期间会话已关闭"),
                ) {
                    return std::task::Poll::Ready(Err(err));
                }
            }
            std::task::Poll::Pending
        })
        .await?;

        Ok((guard, true))
    }
}
impl RepoHandle {
    /// 在本仓库独立串行写队列中执行写操作：
    /// 1. 排队等待写锁期间实时响应 `cancel` 立即中断返回 `Cancelled`，拿锁后实时重验仓库规范身份、恢复状态、实际 HEAD 与 Index 内容指纹；
    /// 2. 检测外部 `<canonical_git_dir>/index.lock`（存在时返回 `ExternalLock` 且原样保留锁文件）；
    /// 3. 在同一 `state` 互斥锁临界区内原子完成 `needs_recovery` 校验、预期版本校验与进入写代际（杜绝并发读插入）；
    /// 4. 无论成功、失败还是取消，均在释放写锁前校验身份并强制重读真实 HEAD / Index、单调推进版本并在释放状态锁后有序广播；
    /// 5. 若写闭包异常 abort/Drop/panic 或写后重扫失败，立即标记 `needs_recovery` 并保留双重错误与操作身份。
    pub async fn execute_write<T, F, Fut>(
        &self,
        request: WriteOpRequest,
        cancel: Option<&CancellationToken>,
        write_op: F,
    ) -> Result<WriteOpOutcome<T>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        self.execute_write_internal(request, cancel, write_op, None, None)
            .await
    }

    /// 在本仓库独立串行写队列中执行写操作，并在写后强制重扫发布新快照后、释放写锁前执行 `post_publish` 回调（P2-04）
    pub async fn execute_write_with_post_publish<T, R, F, Fut, P, PFut>(
        &self,
        request: WriteOpRequest,
        cancel: Option<&CancellationToken>,
        write_op: F,
        post_publish: P,
    ) -> Result<WriteOpOutcome<R>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
        P: FnOnce(T, RepoSnapshot, Option<AppError>) -> PFut,
        PFut: Future<Output = Result<(R, RepoSnapshot), AppError>>,
    {
        self.execute_write_core(
            request,
            None,
            cancel,
            false,
            true,
            write_op,
            post_publish,
            None,
            None,
        )
        .await
    }
}
impl RepoHandle {
    /// 在本仓库独立串行写队列中执行会话绑定写操作，并在写后强制重扫后、释放写锁前执行 `post_publish` 异步收尾回调（R1-P1-08 / R1-P1-10 / R1-P1-11）：
    /// - 入队前、排队等锁期间与拿锁后全程核对不可变 `session_token` 与 `cancel`（零 `tokio::select!`），旧会话关闭或取消触发时立即退出；
    /// - `write_op` 成功且写后重扫成功发布新快照后，**在仍持有 `write_mutex` 未释锁时**调用 `post_publish(val, latest_snapshot, None)`；
    /// - `write_op` 成功但写后重扫失败时，先标记 `needs_recovery` 再**在仍持有 `write_mutex` 时**调用 `post_publish(val, self.latest_snapshot(), Some(rescan_err))`，
    ///   确保已成功的远端同步不会因后续刷新失败被伪装为写入失败；
    /// - `write_op` 返回 `Err(_)` 时不调用 `post_publish`，沿用既有错误与双重错误返回路径。
    pub async fn execute_write_for_session_with_post_publish<T, R, F, Fut, P, PFut>(
        &self,
        request: WriteOpRequest,
        session_token: &RepoSessionToken,
        cancel: Option<&CancellationToken>,
        write_op: F,
        post_publish: P,
    ) -> Result<WriteOpOutcome<R>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
        P: FnOnce(T, RepoSnapshot, Option<AppError>) -> PFut,
        PFut: Future<Output = Result<(R, RepoSnapshot), AppError>>,
    {
        self.execute_write_core(
            request,
            Some(session_token),
            cancel,
            true,
            true,
            write_op,
            post_publish,
            None,
            None,
        )
        .await
    }
}
impl RepoHandle {
    /// 仅测试用：支持注入 `post_rescan_hook` 的会话绑定写操作入口（用于在真实写路径中确定性触发写后强制重扫失败，W3A-R2-P1-06）
    #[cfg(test)]
    pub(crate) async fn execute_write_for_session_with_post_publish_and_rescan_hook_for_test<
        T,
        R,
        F,
        Fut,
        P,
        PFut,
    >(
        &self,
        request: WriteOpRequest,
        session_token: &RepoSessionToken,
        cancel: Option<&CancellationToken>,
        write_op: F,
        post_publish: P,
        post_rescan_hook: Option<PostScanHook>,
    ) -> Result<WriteOpOutcome<R>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
        P: FnOnce(T, RepoSnapshot, Option<AppError>) -> PFut,
        PFut: Future<Output = Result<(R, RepoSnapshot), AppError>>,
    {
        self.execute_write_core(
            request,
            Some(session_token),
            cancel,
            true,
            true,
            write_op,
            post_publish,
            None,
            post_rescan_hook,
        )
        .await
    }

    /// 仅测试用：带 `post_sync_scan_hook` 的会话绑定写操作入口（用于在进入写代际之前暂停以验证同版本重开旧凭据失效，P2-R9-01）
    #[cfg(test)]
    pub(crate) async fn execute_write_for_session_with_post_sync_scan_hook_for_test<
        T,
        F,
        Fut,
        H,
    >(
        &self,
        request: WriteOpRequest,
        session_token: &RepoSessionToken,
        cancel: Option<&CancellationToken>,
        write_op: F,
        post_sync_scan_hook: H,
    ) -> Result<WriteOpOutcome<T>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
        H: FnOnce() + Send + 'static,
    {
        self.execute_write_core(
            request,
            Some(session_token),
            cancel,
            true,
            false,
            write_op,
            |value, snapshot, _rescan_err| async move { Ok((value, snapshot)) },
            Some(Box::new(post_sync_scan_hook)),
            None,
        )
        .await
    }

    pub(super) async fn execute_write_internal<T, F, Fut>(
        &self,
        request: WriteOpRequest,
        cancel: Option<&CancellationToken>,
        write_op: F,
        post_sync_scan_hook: Option<PostScanHook>,
        post_rescan_hook: Option<PostScanHook>,
    ) -> Result<WriteOpOutcome<T>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        self.execute_write_core(
            request,
            None,
            cancel,
            false,
            false,
            write_op,
            |value, snapshot, _rescan_err| async move { Ok((value, snapshot)) },
            post_sync_scan_hook,
            post_rescan_hook,
        )
        .await
    }
}
impl RepoHandle {
    pub(super) fn publish_forced_rescan_inner(
        &self,
        mut scan: RepoScanResult,
        simple_guard: Option<&mut SimpleEpochGuard<'_>>,
        write_guard: Option<&mut ActiveWriteEpochGuard<'_>>,
    ) -> RepoSnapshot {
        let publish_plan = {
            let mut guard = lock_mutex(&self.state);

            let next_state_version = guard.state_version.saturating_add(1);
            let index_changed = !scan
                .index_fingerprint
                .content_equals(&guard.latest_index_fingerprint);
            let next_index_version = if index_changed {
                guard.index_version.saturating_add(1)
            } else {
                guard.index_version
            };

            scan.snapshot.state_version = next_state_version;
            scan.snapshot.index_version = next_index_version;
            scan.fixed_index_snapshot.index_version = next_index_version;

            let published_targets = Arc::new(scan.published_worktree_targets);
            guard.state_version = next_state_version;
            guard.index_version = next_index_version;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.latest_completed_read_seq = guard.next_read_seq;
            guard.active_write_epoch = None;
            guard.recovery = RecoveryState::default();
            guard.latest_snapshot = scan.snapshot.clone();
            guard.latest_index_fingerprint = scan.index_fingerprint.clone();
            guard.latest_fixed_index_snapshot = scan.fixed_index_snapshot;
            guard.latest_worktree_fingerprint = scan.worktree_fingerprint;
            guard.latest_published_worktree_targets = Arc::clone(&published_targets);
            guard.latest_prepared_worktree_targets.clear();

            if let Some(sg) = simple_guard {
                sg.disarm();
            }
            if let Some(wg) = write_guard {
                wg.disarm();
            }

            (
                next_state_version,
                next_index_version,
                guard.publish_epoch,
                guard.next_read_seq,
                scan.index_fingerprint,
                scan.snapshot,
                published_targets,
            )
        };

        let (next_state, next_index, next_epoch, next_read_seq, fp, snapshot, published_targets) =
            publish_plan;
        crate::git::reader::record_published_scan_worktree_targets(
            &snapshot,
            &fp,
            &self.canonical_worktree_root,
            &self.canonical_git_dir,
            (*published_targets).clone(),
        );
        self.coordinator.sync_watermarks(
            next_state,
            next_index,
            next_epoch,
            next_read_seq,
            Some(&fp),
        );
        self.broadcast_snapshot(snapshot.clone());
        snapshot
    }
}
impl RepoHandle {
    pub(super) fn mark_rescan_failure(
        &self,
        operation_id: &str,
        primary_err: Option<&AppError>,
        rescan_err: &AppError,
        epoch_guard: &mut ActiveWriteEpochGuard<'_>,
    ) -> (u64, u64) {
        let (fb_state, fb_index, next_epoch, next_read_seq) = {
            let mut guard = lock_mutex(&self.state);
            guard.active_write_epoch = None;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.recovery.needs_recovery = true;
            guard.recovery.last_failed_op_id = Some(operation_id.to_string());
            guard.recovery.primary_error = primary_err.map(|e| e.message.clone());
            guard.recovery.rescan_error = Some(rescan_err.message.clone());
            epoch_guard.disarm();
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
            )
        };
        self.coordinator
            .sync_watermarks(fb_state, fb_index, next_epoch, next_read_seq, None);
        (fb_state, fb_index)
    }
}
impl RepoHandle {
    /// 在写操作本身已成功但写后刷新（例如分支操作后的 `list_refs` 或版本对齐）失败时，
    /// 原子置位 `recovery.needs_recovery = true` 以在恢复完成前阻止后续写操作重复执行，
    /// 并返回当前最新 `(state_version, index_version)`（C-R1-P1-04）。
    pub fn mark_post_write_refresh_failure(
        &self,
        operation_id: &str,
        refresh_err: &AppError,
    ) -> (u64, u64) {
        let (fb_state, fb_index, next_epoch, next_read_seq) = {
            let mut guard = lock_mutex(&self.state);
            guard.active_write_epoch = None;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.recovery.needs_recovery = true;
            guard.recovery.last_failed_op_id = Some(operation_id.to_string());
            guard.recovery.primary_error = None;
            guard.recovery.rescan_error = Some(sanitize_diagnostic(&refresh_err.message));
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
            )
        };
        self.coordinator
            .sync_watermarks(fb_state, fb_index, next_epoch, next_read_seq, None);
        (fb_state, fb_index)
    }
}
