use super::*;

#[derive(Clone)]
pub(super) struct WatcherShared {
    pub(super) handle: Arc<RepoHandle>,
    /// 启动监听器时绑定的不可变仓库会话令牌（用于会话关闭联动自停与防错代摘除）
    pub(super) session_token: Arc<RepoSessionToken>,
    pub(super) config: WatchConfig,
    pub(super) identity: WatcherIdentity,
    pub(super) limits: ProbeLimits,
    pub(super) stopped: Arc<AtomicBool>,
    pub(super) cancel_token: CancellationToken,
    pub(super) wakeup: Arc<Notify>,
    pub(super) pending: Arc<StdMutex<PendingBatch>>,
    pub(super) metrics: Arc<WatchMetricsAtomic>,
    pub(super) sync_state: Arc<StdMutex<ProbeSyncState>>,
    pub(super) probe_epoch: Arc<AtomicU64>,
    pub(super) scan_mutex: Arc<AsyncMutex<()>>,
    pub(super) drift_error: Arc<StdMutex<Option<String>>>,
    pub(super) blocking_probes: Arc<BlockingProbeTracker>,
    #[cfg(test)]
    pub(super) test_fail_refreshes: Arc<AtomicUsize>,
}

impl WatcherShared {
    /// 查询监听器是否已停止或所属打开会话已被关闭
    pub(super) fn is_stopped_or_session_closed(&self) -> bool {
        self.stopped.load(Ordering::SeqCst) || self.session_token.is_closed()
    }

    pub(super) fn drift_error_message(&self) -> Option<String> {
        lock_mutex(&self.drift_error).clone()
    }

    pub(super) fn ensure_running_for_action(&self) -> Result<(), AppError> {
        if !self.is_stopped_or_session_closed() {
            return Ok(());
        }
        if self.session_token.is_closed() && !self.stopped.swap(true, Ordering::SeqCst) {
            self.cancel_token.cancel();
            self.wakeup.notify_waiters();
        }
        let (state_ver, index_ver) = self.handle.current_versions();
        if let Some(reason) = self.drift_error_message() {
            return Err(AppError::stale_state(
                format!(
                    "Repository watcher '{}' stopped due to identity drift: {reason}",
                    self.handle.repo_id()
                ),
                None,
                Some(state_ver),
                Some(index_ver),
            ));
        }
        Err(AppError::cancelled(
            None,
            format!(
                "Repository watcher '{}' (session {}) is stopped",
                self.handle.repo_id(),
                self.session_token.session_generation()
            ),
            Some(state_ver),
            Some(index_ver),
        ))
    }

    pub(super) fn record_drift_and_stop(&self, reason: String) {
        let sanitized = sanitize_diagnostic(&reason);
        {
            let mut guard = lock_mutex(&self.drift_error);
            if guard.is_none() {
                *guard = Some(sanitized);
            }
        }
        self.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
        self.stopped.store(true, Ordering::SeqCst);
        self.cancel_token.cancel();
        self.wakeup.notify_waiters();
    }

    pub(super) fn record_transient_failure(&self, kind: WatchEventKind) {
        let now = TokioInstant::now();
        {
            let mut sync = lock_mutex(&self.sync_state);
            sync.dirty_kind = Some(WatchEventKind::merge_batch_kind(sync.dirty_kind, kind));
            sync.consecutive_errors = sync.consecutive_errors.saturating_add(1);
            let backoff = compute_retry_backoff(
                self.config.effective_poll_interval(),
                sync.consecutive_errors,
            );
            sync.next_retry_at = Some(now + backoff);
        }
        self.wakeup.notify_one();
    }

    pub(super) fn commit_published_probe(&self, probe: ProbeState) {
        let incomplete = probe.incomplete;
        let mut sync = lock_mutex(&self.sync_state);
        sync.last_probe_incomplete = incomplete;
        sync.published = Some(probe.clone());
        sync.observed = Some(probe);
        sync.startup_reconciled = true;
        sync.dirty_kind = None;
        sync.consecutive_errors = 0;
        sync.next_retry_at = None;
        sync.last_authoritative_rescan_at = TokioInstant::now();
        drop(sync);
        self.probe_epoch.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) async fn verify_identity_async(&self) -> Result<(), String> {
        let identity = self.identity.clone();
        let cancel_flag = Arc::clone(&self.stopped);
        let probe_guard = self.blocking_probes.enter();
        let joined = tokio::task::spawn_blocking(move || {
            let _guard = probe_guard;
            if cancel_flag.load(Ordering::Acquire) {
                return Ok(());
            }
            identity.verify_sync()
        })
        .await;
        match joined {
            Ok(res) => res,
            Err(err) => Err(format!(
                "Failed joining repository identity verification task: {err}"
            )),
        }
    }

    pub(super) async fn probe_repo_state_async(&self) -> Result<ProbeState, ProbeError> {
        if self.is_stopped_or_session_closed() {
            return Err(ProbeError::Cancelled);
        }
        let identity = self.identity.clone();
        let limits = self.limits;
        let cancel_flag = Arc::clone(&self.stopped);
        let tracked_paths = collect_tracked_repo_paths(&self.handle);
        let probe_guard = self.blocking_probes.enter();

        tokio::task::spawn_blocking(move || {
            let _guard = probe_guard;
            probe_repo_state_sync(&identity, &tracked_paths, limits, &cancel_flag)
        })
        .await
        .map_err(|err| {
            ProbeError::Failed(AppError::internal_error(format!(
                "Failed joining repository watcher probe task: {err}"
            )))
        })?
    }

    fn consume_injected_refresh_failure(&self) -> Result<(), AppError> {
        #[cfg(test)]
        {
            let mut current = self.test_fail_refreshes.load(Ordering::SeqCst);
            while current > 0 {
                match self.test_fail_refreshes.compare_exchange_weak(
                    current,
                    current - 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => {
                        return Err(AppError::io_error(
                            "Injected transient refresh_snapshot failure for test",
                        ));
                    }
                    Err(observed) => current = observed,
                }
            }
        }
        Ok(())
    }

    pub(super) async fn run_refresh_snapshot(&self) -> Result<RepoSnapshot, AppError> {
        self.consume_injected_refresh_failure()?;
        self.handle.refresh_snapshot(Some(&self.cancel_token)).await
    }

    /// 启动期校验专用刷新：先执行纯只读扫描并与当前权威基线对比，在调用
    /// `RepoHandle::try_commit_read_scan` 对外发布/广播新快照之前即完成 `last_event_kind` 更新，
    /// 彻底消除订阅者收到新快照瞬间读取 `metrics().last_event_kind` 仍滞后为 `None` 或旧值的竞态。
    async fn run_refresh_snapshot_aligning_event_kind(
        &self,
        before_snap: &RepoSnapshot,
    ) -> Result<RepoSnapshot, AppError> {
        self.consume_injected_refresh_failure()?;
        if self.cancel_token.is_cancelled() {
            let (cur_state, cur_index) = self.handle.current_versions();
            return Err(AppError::cancelled(
                None,
                "Snapshot refresh cancelled before execution",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        // 复用只读入口完成实时身份复核并取得 EnvFixState，随后按与 `RepoHandle::refresh_snapshot`
        // 相同的票据 + 冻结身份流程执行纯只读扫描（此时尚未对外发布快照）
        let cancel = Some(&self.cancel_token);
        let env_state = self
            .handle
            .run_readonly_task(cancel, |ctx| async move { Ok(ctx.env_state) })
            .await?;

        let ticket = self.handle.begin_read_ticket();
        let expected_identity = FrozenRepoIdentity {
            worktree_root: self.identity.worktree_root.clone(),
            git_dir: self.identity.git_dir.clone(),
            common_dir: self.identity.common_dir.clone(),
            is_linked_worktree: self.identity.is_linked_worktree,
        };
        let extra_envs = self.handle.git_env_overrides();
        let scan = scan_repo_snapshot_with_expected_identity_and_envs(
            self.handle.repo_id(),
            self.handle.worktree_root(),
            Some(&expected_identity),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &env_state,
            &extra_envs,
            cancel,
        )
        .await?;

        // 提交前再次核验实时仓库身份，并在同一只读状态读中捕获最新权威基线用于预推断事件类型
        let (latest_snap, latest_fixed) = self
            .handle
            .run_readonly_task(cancel, |ctx| async move {
                Ok((ctx.snapshot, ctx.fixed_index_snapshot))
            })
            .await?;

        let index_changed = !scan
            .index_fingerprint
            .content_equals(&latest_fixed.index_fingerprint);
        let content_changed = !snapshot_content_equals(&scan.snapshot, &latest_snap);
        let likely_will_commit = !ticket.started_during_write
            && latest_snap.state_version == ticket.captured_state_version
            && latest_snap.index_version == ticket.captured_index_version
            && (index_changed || content_changed);

        let prev_kind = self.metrics.last_event_kind();
        let pre_updated = if likely_will_commit {
            let inferred = infer_snapshot_change_kind_with_index_hint(
                &latest_snap,
                &scan.snapshot,
                index_changed,
            );
            self.metrics.set_last_event_kind(inferred);
            true
        } else {
            false
        };

        let outcome = match self.handle.try_commit_read_scan(ticket, scan) {
            Ok(outcome) => outcome,
            Err(err) => {
                if pre_updated {
                    self.metrics.set_last_event_kind_opt(prev_kind);
                }
                return Err(err);
            }
        };

        if outcome.applied {
            // 若本次仅由 `worktree_fingerprint` 变化触发提交（例如同一脏文件二次编辑），兜底补齐指标
            if !pre_updated {
                let inferred = infer_snapshot_change_kind(before_snap, &outcome.snapshot);
                self.metrics.set_last_event_kind(inferred);
            }
        } else if outcome.snapshot.state_version > before_snap.state_version {
            // 扫描期间并发写入/刷新推进了快照版本：按实际版本跨度对齐事件类型
            let inferred = infer_snapshot_change_kind(before_snap, &outcome.snapshot);
            self.metrics.set_last_event_kind(inferred);
        } else if pre_updated {
            // 未发生任何版本推进（如被并发写代际拒收且版本未前进），还原预写指标避免脏值残留
            self.metrics.set_last_event_kind_opt(prev_kind);
        }

        Ok(outcome.snapshot)
    }

    /// 刷新成功后补齐新纳入 `FixedIndexSnapshot` 的已追踪路径基线并做一次幂等复核：
    /// 确保 `published` 中的新追踪路径摘要严格早于权威快照，避免直接吸收刷新期间到达的新修改。
    pub(super) async fn reconcile_newly_tracked_paths(
        &self,
        pre_scan_probe: &mut ProbeState,
        after_snap: RepoSnapshot,
        align_event_kind_before_publish: bool,
    ) -> Result<RepoSnapshot, ProbeError> {
        let current_tracked = collect_tracked_repo_paths(&self.handle);
        pre_scan_probe
            .tracked_files
            .retain(|path, _| current_tracked.contains(path));

        let missing_paths: Vec<String> = current_tracked
            .iter()
            .filter(|path| !pre_scan_probe.tracked_files.contains_key(*path))
            .cloned()
            .collect();
        if missing_paths.is_empty() {
            return Ok(after_snap);
        }

        let identity = self.identity.clone();
        let limits = self.limits;
        let cancel_flag = Arc::clone(&self.stopped);
        let total_tracked = current_tracked.len();
        let probe_guard = self.blocking_probes.enter();

        let probed_missing = tokio::task::spawn_blocking(move || {
            let _guard = probe_guard;
            if cancel_flag.load(Ordering::Acquire) {
                return Err(ProbeError::Cancelled);
            }
            identity
                .verify_sync()
                .map_err(ProbeError::IdentityDrifted)?;
            let excluded = ExcludedSubtrees::from_identity(&identity);
            let should_hash_content = total_tracked <= limits.max_tracked_content_hash_files;
            let mut remaining_io = limits.max_probe_total_io_bytes;
            let mut ctx = ProbeRunCtx {
                limits,
                remaining_io_bytes: &mut remaining_io,
                cancel_flag: &cancel_flag,
                incomplete: !should_hash_content,
            };
            let mut entries = Vec::with_capacity(missing_paths.len());
            for repo_path in missing_paths {
                if let Some(digest) = probe_single_tracked_file(
                    &identity,
                    &excluded,
                    &repo_path,
                    should_hash_content,
                    &mut ctx,
                )? {
                    entries.push((repo_path, digest));
                }
            }
            identity
                .verify_sync()
                .map_err(ProbeError::IdentityDrifted)?;
            Ok::<(Vec<(String, u64)>, bool), ProbeError>((entries, ctx.incomplete))
        })
        .await
        .map_err(|err| {
            ProbeError::Failed(AppError::internal_error(format!(
                "Failed joining newly tracked paths probe task: {err}"
            )))
        })??;

        let (entries, missing_incomplete) = probed_missing;
        for (repo_path, digest) in entries {
            pre_scan_probe.tracked_files.insert(repo_path, digest);
        }
        pre_scan_probe.worktree_incomplete |= missing_incomplete;
        pre_scan_probe.incomplete =
            pre_scan_probe.metadata_incomplete || pre_scan_probe.worktree_incomplete;

        // 幂等复核：若新追踪路径在首次刷新到探测基线之间发生了变更，此次刷新会推进版本；若无变化则不虚增版本
        let verified_snap = if align_event_kind_before_publish {
            self.run_refresh_snapshot_aligning_event_kind(&after_snap)
                .await
                .map_err(ProbeError::Failed)?
        } else {
            self.run_refresh_snapshot()
                .await
                .map_err(ProbeError::Failed)?
        };
        let latest_tracked = collect_tracked_repo_paths(&self.handle);
        pre_scan_probe
            .tracked_files
            .retain(|path, _| latest_tracked.contains(path));
        Ok(verified_snap)
    }

    pub(super) async fn handle_refresh_error(
        &self,
        err: AppError,
        failure_kind: WatchEventKind,
    ) -> AppError {
        if self.stopped.load(Ordering::SeqCst) && err.code == AppErrorCode::Cancelled {
            return err;
        }
        if let Err(drift_msg) = self.verify_identity_async().await {
            self.record_drift_and_stop(drift_msg);
            let (state_ver, index_ver) = self.handle.current_versions();
            return AppError::stale_state(
                format!(
                    "Repository watcher '{}' stopped due to identity drift",
                    self.handle.repo_id()
                ),
                None,
                Some(state_ver),
                Some(index_ver),
            );
        }
        self.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
        self.record_transient_failure(failure_kind);
        err
    }

    /// 启动期权威校验：核对盘面与 `RepoHandle` 已发布初始快照是否一致，确保启动前变更不被吸收为基线（P1-10）；
    /// 无真实变化时 `refresh_snapshot` 幂等不虚增版本，有变化时在快照对外发布前对齐 `last_event_kind` 且不虚增事件触发统计。
    pub(super) async fn reconcile_startup_if_needed(&self) {
        let _scan_guard = self.scan_mutex.lock().await;
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let already_reconciled = lock_mutex(&self.sync_state).startup_reconciled;
        if already_reconciled {
            return;
        }

        if let Err(drift_msg) = self.verify_identity_async().await {
            self.record_drift_and_stop(drift_msg);
            return;
        }

        let before_snap = self.handle.latest_snapshot();
        let mut pre_scan_probe = match self.probe_repo_state_async().await {
            Ok(probe) => probe,
            Err(ProbeError::IdentityDrifted(msg)) => {
                self.record_drift_and_stop(msg);
                return;
            }
            Err(ProbeError::Cancelled) => return,
            Err(ProbeError::Failed(_)) => {
                self.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
                self.record_transient_failure(WatchEventKind::Worktree);
                return;
            }
        };

        if self.stopped.load(Ordering::SeqCst) {
            return;
        }

        match self
            .run_refresh_snapshot_aligning_event_kind(&before_snap)
            .await
        {
            Ok(after_snap) => match self
                .reconcile_newly_tracked_paths(&mut pre_scan_probe, after_snap, true)
                .await
            {
                Ok(final_snap) => {
                    if final_snap.state_version > before_snap.state_version
                        && self.metrics.last_event_kind().is_none()
                    {
                        let inferred = infer_snapshot_change_kind(&before_snap, &final_snap);
                        self.metrics.set_last_event_kind(inferred);
                    }
                    self.commit_published_probe(pre_scan_probe);
                }
                Err(ProbeError::IdentityDrifted(msg)) => {
                    self.record_drift_and_stop(msg);
                }
                Err(ProbeError::Cancelled) => {}
                Err(ProbeError::Failed(err)) => {
                    let _ = self
                        .handle_refresh_error(err, WatchEventKind::Worktree)
                        .await;
                }
            },
            Err(err) => {
                let _ = self
                    .handle_refresh_error(err, WatchEventKind::Worktree)
                    .await;
            }
        }
    }

    pub(super) async fn execute_debounced_batch_locked(
        &self,
        batch: ReadyBatch,
        count_coalesced: bool,
    ) -> Result<RepoSnapshot, AppError> {
        self.ensure_running_for_action()?;
        if let Err(drift_msg) = self.verify_identity_async().await {
            self.record_drift_and_stop(drift_msg);
            return self
                .ensure_running_for_action()
                .map(|()| self.handle.latest_snapshot());
        }

        let mut pre_scan_probe = match self.probe_repo_state_async().await {
            Ok(probe) => probe,
            Err(ProbeError::IdentityDrifted(msg)) => {
                self.record_drift_and_stop(msg);
                return self
                    .ensure_running_for_action()
                    .map(|()| self.handle.latest_snapshot());
            }
            Err(ProbeError::Cancelled) => {
                let (state_ver, index_ver) = self.handle.current_versions();
                return Err(AppError::cancelled(
                    None,
                    format!("Repository watcher '{}' is stopped", self.handle.repo_id()),
                    Some(state_ver),
                    Some(index_ver),
                ));
            }
            Err(ProbeError::Failed(err)) => {
                self.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
                self.record_transient_failure(batch.kind);
                return Err(err);
            }
        };

        if count_coalesced {
            let coalesced = batch.event_count.saturating_sub(1) as u64;
            if coalesced > 0 {
                self.metrics
                    .coalesced_events
                    .fetch_add(coalesced, Ordering::SeqCst);
            }
            if batch.storm_triggered {
                self.metrics.storm_coalesces.fetch_add(1, Ordering::SeqCst);
            }
        }
        self.metrics.scans_triggered.fetch_add(1, Ordering::SeqCst);
        self.metrics.debounced_scans.fetch_add(1, Ordering::SeqCst);
        self.metrics.set_last_event_kind(batch.kind);

        match self.run_refresh_snapshot().await {
            Ok(snapshot) => match self
                .reconcile_newly_tracked_paths(&mut pre_scan_probe, snapshot, false)
                .await
            {
                Ok(final_snap) => {
                    self.commit_published_probe(pre_scan_probe);
                    Ok(final_snap)
                }
                Err(ProbeError::IdentityDrifted(msg)) => {
                    self.record_drift_and_stop(msg);
                    self.ensure_running_for_action()
                        .map(|()| self.handle.latest_snapshot())
                }
                Err(ProbeError::Cancelled) => {
                    let (state_ver, index_ver) = self.handle.current_versions();
                    Err(AppError::cancelled(
                        None,
                        format!("Repository watcher '{}' is stopped", self.handle.repo_id()),
                        Some(state_ver),
                        Some(index_ver),
                    ))
                }
                Err(ProbeError::Failed(err)) => {
                    Err(self.handle_refresh_error(err, batch.kind).await)
                }
            },
            Err(err) => Err(self.handle_refresh_error(err, batch.kind).await),
        }
    }
}
