use super::*;

/// 单仓库定向防抖监听器：以只读轮询与事件注入作为刷新触发信号，防抖合并后统一驱动 `RepoHandle::refresh_snapshot`
///
/// 注：当前使用跨平台纯标准库/Tokio 定向探测、焦点校验与不完整探测有界权威重扫兜底；
/// 原生 `notify` crate 事件源待 `src-tauri/Cargo.toml` 冻结变更审批后直接接入 `notify_raw_paths`。
pub struct RepoWatcher {
    shared: WatcherShared,
    startup_settled_rx: watch::Receiver<bool>,
    loop_exited_rx: watch::Receiver<bool>,
    task_handle: StdMutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for RepoWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepoWatcher")
            .field("repo_id", &self.shared.handle.repo_id())
            .field("session_generation", &self.session_generation())
            .field("config", &self.shared.config)
            .field("running", &self.is_running())
            .field("drift_error", &self.drift_error())
            .field("metrics", &self.metrics())
            .finish()
    }
}

impl RepoWatcher {
    /// 启动指定仓库的后台定向防抖监听器（必须在活跃 Tokio runtime 内调用，初始化异步执行不阻塞调用线程）
    pub fn start(handle: Arc<RepoHandle>, config: WatchConfig) -> Result<Self, AppError> {
        let rt_handle = tokio::runtime::Handle::try_current().map_err(|_| {
            AppError::internal_error(
                "Active Tokio runtime is required to start RepoWatcher background task",
            )
        })?;
        let identity = WatcherIdentity::capture(&handle);
        Ok(Self::start_with_prepared(
            &rt_handle,
            handle,
            config,
            identity,
            ProbeLimits::default(),
        ))
    }

    #[cfg(test)]
    pub(super) fn start_with_limits(
        handle: Arc<RepoHandle>,
        config: WatchConfig,
        limits: ProbeLimits,
    ) -> Result<Self, AppError> {
        let rt_handle = tokio::runtime::Handle::try_current().map_err(|_| {
            AppError::internal_error(
                "Active Tokio runtime is required to start RepoWatcher background task",
            )
        })?;
        let identity = WatcherIdentity::capture(&handle);
        Ok(Self::start_with_prepared(
            &rt_handle, handle, config, identity, limits,
        ))
    }

    pub(super) fn start_with_prepared(
        rt_handle: &tokio::runtime::Handle,
        handle: Arc<RepoHandle>,
        config: WatchConfig,
        identity: WatcherIdentity,
        limits: ProbeLimits,
    ) -> Self {
        let (startup_settled_tx, startup_settled_rx) = watch::channel(false);
        let (loop_exited_tx, loop_exited_rx) = watch::channel(false);

        let session_token = handle.session_token();
        let shared = WatcherShared {
            handle,
            session_token,
            config,
            identity,
            limits,
            stopped: Arc::new(AtomicBool::new(false)),
            cancel_token: CancellationToken::new(),
            wakeup: Arc::new(Notify::new()),
            pending: Arc::new(StdMutex::new(PendingBatch::default())),
            metrics: Arc::new(WatchMetricsAtomic::default()),
            sync_state: Arc::new(StdMutex::new(ProbeSyncState::new())),
            probe_epoch: Arc::new(AtomicU64::new(0)),
            scan_mutex: Arc::new(AsyncMutex::new(())),
            drift_error: Arc::new(StdMutex::new(None)),
            blocking_probes: BlockingProbeTracker::new(),
            #[cfg(test)]
            test_fail_refreshes: Arc::new(AtomicUsize::new(0)),
        };

        let loop_shared = shared.clone();
        let task_handle = rt_handle.spawn(run_watcher_loop(
            loop_shared,
            startup_settled_tx,
            loop_exited_tx,
        ));

        Self {
            shared,
            startup_settled_rx,
            loop_exited_rx,
            task_handle: StdMutex::new(Some(task_handle)),
        }
    }

    /// 返回当前监听仓库的稳定唯一标识 `repo_id`
    pub fn repo_id(&self) -> &str {
        self.shared.handle.repo_id()
    }

    /// 返回当前监听器绑定的仓库打开会话代次（用于防错代停止校验）
    pub fn session_generation(&self) -> u64 {
        self.shared.session_token.session_generation()
    }

    /// 返回当前监听器绑定的打开会话令牌引用
    pub fn session_token(&self) -> &Arc<RepoSessionToken> {
        &self.shared.session_token
    }

    /// 返回绑定的 `RepoHandle` 引用
    pub fn handle(&self) -> &Arc<RepoHandle> {
        &self.shared.handle
    }

    /// 返回当前生效的监听配置
    pub fn config(&self) -> &WatchConfig {
        &self.shared.config
    }

    /// 查询后台监听任务当前是否仍在运行
    pub fn is_running(&self) -> bool {
        !self.shared.is_stopped_or_session_closed() && !*self.loop_exited_rx.borrow()
    }

    /// 若监听器因工作树根目录或 `git_dir` 发生漂移而自停，返回脱敏后的漂移错误说明
    pub fn drift_error(&self) -> Option<String> {
        self.shared.drift_error_message()
    }

    /// 查询最近一次探测是否触发条目/深度/I/O 预算上限并安排了有界权威重扫
    pub fn is_last_probe_incomplete(&self) -> bool {
        lock_mutex(&self.shared.sync_state).last_probe_incomplete
    }

    /// 获取当前监听器指标快照（无锁原子读取）
    pub fn metrics(&self) -> WatchMetrics {
        self.shared.metrics.snapshot()
    }

    /// 使用当前仓库路径上下文对指定路径执行定向分类
    pub fn classify_path(&self, path: &Path) -> WatchedPathClass {
        classify_watched_path(
            self.shared.handle.worktree_root(),
            self.shared.handle.git_dir(),
            self.shared.handle.common_dir(),
            path,
        )
    }

    /// 测试专用：注入连续 `count` 次暂时性 `refresh_snapshot` 失败，用于确定性验证失败保留脏状态与退避重试
    #[cfg(test)]
    pub(super) fn inject_transient_refresh_failures(&self, count: usize) {
        self.shared
            .test_fail_refreshes
            .store(count, Ordering::SeqCst);
    }

    /// 注入一批原始变更路径信号（用于外部事件源与确定性风暴/过滤测试）：
    /// - 严格排除 `objects/` 并计入 `ignored_objects_events`；
    /// - 跳过未追踪噪声目录并计入 `ignored_noise_dir_events`，但若路径属于当前 `FixedIndexSnapshot.entries` 中已追踪文件则不漏报；
    /// - 合法事件进入防抖合并队列，唤醒后台任务按防抖窗口统一调用 `RepoHandle::refresh_snapshot`。
    pub fn notify_raw_paths(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.shared.is_stopped_or_session_closed() {
            return;
        }

        let worktree_root = self.shared.handle.worktree_root();
        let git_dir = self.shared.handle.git_dir();
        let common_dir = self.shared.handle.common_dir();
        let clean_worktree = clean_lexical_path(worktree_root);
        let clean_git_dir = clean_lexical_path(git_dir);
        let clean_common_dir = clean_lexical_path(common_dir);

        let mut tracked_segments_cache: Option<HashSet<Vec<OsString>>> = None;
        let mut raw_count = 0u64;
        let mut accepted_count = 0usize;
        let mut ignored_objects = 0u64;
        let mut ignored_noise = 0u64;
        let mut ignored_other = 0u64;
        let mut batch_kind: Option<WatchEventKind> = None;

        for path in paths {
            raw_count = raw_count.saturating_add(1);
            let class = classify_watched_path(worktree_root, git_dir, common_dir, &path);
            match class {
                WatchedPathClass::GitMetadata => {
                    accepted_count = accepted_count.saturating_add(1);
                    batch_kind = Some(WatchEventKind::merge_batch_kind(
                        batch_kind,
                        WatchEventKind::GitMetadata,
                    ));
                }
                WatchedPathClass::Worktree => {
                    accepted_count = accepted_count.saturating_add(1);
                    batch_kind = Some(WatchEventKind::merge_batch_kind(
                        batch_kind,
                        WatchEventKind::Worktree,
                    ));
                }
                WatchedPathClass::IgnoredObjects => {
                    ignored_objects = ignored_objects.saturating_add(1);
                }
                WatchedPathClass::IgnoredNoiseDir => {
                    // 若噪声目录内路径属于当前 Index 已追踪文件，仍需触发重扫确保不漏报
                    let resolved = resolve_candidate_path(
                        &clean_worktree,
                        &clean_git_dir,
                        &clean_common_dir,
                        &path,
                    );
                    let is_tracked = strip_prefix_with_safe_alias(&resolved, &clean_worktree)
                        .is_some_and(|rel| {
                            let tracked_set = tracked_segments_cache.get_or_insert_with(|| {
                                build_tracked_segments_set(&self.shared.handle)
                            });
                            let cand_segs: Vec<OsString> = rel
                                .components()
                                .filter_map(|comp| match comp {
                                    Component::Normal(seg) => Some(seg.to_os_string()),
                                    _ => None,
                                })
                                .collect();
                            !cand_segs.is_empty() && tracked_set.contains(&cand_segs)
                        });

                    if is_tracked {
                        accepted_count = accepted_count.saturating_add(1);
                        batch_kind = Some(WatchEventKind::merge_batch_kind(
                            batch_kind,
                            WatchEventKind::Worktree,
                        ));
                    } else {
                        ignored_noise = ignored_noise.saturating_add(1);
                    }
                }
                WatchedPathClass::IgnoredGitInternal | WatchedPathClass::OutsideRepo => {
                    ignored_other = ignored_other.saturating_add(1);
                }
            }
        }

        self.shared
            .metrics
            .raw_events_received
            .fetch_add(raw_count, Ordering::SeqCst);
        if ignored_objects > 0 {
            self.shared
                .metrics
                .ignored_objects_events
                .fetch_add(ignored_objects, Ordering::SeqCst);
        }
        if ignored_noise > 0 {
            self.shared
                .metrics
                .ignored_noise_dir_events
                .fetch_add(ignored_noise, Ordering::SeqCst);
        }
        if ignored_other > 0 {
            self.shared
                .metrics
                .ignored_other_events
                .fetch_add(ignored_other, Ordering::SeqCst);
        }

        if accepted_count > 0 {
            self.shared
                .metrics
                .accepted_events
                .fetch_add(accepted_count as u64, Ordering::SeqCst);
            if !self.shared.stopped.load(Ordering::SeqCst) {
                let kind = batch_kind.unwrap_or(WatchEventKind::Worktree);
                enqueue_accepted_events(
                    &self.shared.pending,
                    accepted_count,
                    kind,
                    self.shared.config.effective_storm_threshold(),
                    TokioInstant::now(),
                );
                self.shared.wakeup.notify_one();
            }
        }
    }

    /// 等待启动期权威校验落定并立即冲洗当前待合并防抖批次，便于确定性验收验证（已停止实例直接拒绝）
    pub async fn flush(&self) -> Result<RepoSnapshot, AppError> {
        self.shared.ensure_running_for_action()?;
        let mut startup_rx = self.startup_settled_rx.clone();
        while !*startup_rx.borrow_and_update() {
            if self.shared.stopped.load(Ordering::SeqCst) {
                break;
            }
            if startup_rx.changed().await.is_err() {
                break;
            }
        }
        self.shared.ensure_running_for_action()?;

        let _scan_guard = self.shared.scan_mutex.lock().await;
        self.shared.ensure_running_for_action()?;

        let maybe_batch = {
            let mut pending = lock_mutex(&self.shared.pending);
            take_pending_batch_locked(&mut pending)
        };
        if let Some(mut batch) = maybe_batch {
            let prior_dirty = lock_mutex(&self.shared.sync_state).dirty_kind;
            if let Some(dirty_kind) = prior_dirty {
                batch.kind = WatchEventKind::merge_batch_kind(Some(dirty_kind), batch.kind);
            }
            return self
                .shared
                .execute_debounced_batch_locked(batch, true)
                .await;
        }

        let dirty_kind = lock_mutex(&self.shared.sync_state).dirty_kind;
        if let Some(kind) = dirty_kind {
            return self
                .shared
                .execute_debounced_batch_locked(
                    ReadyBatch {
                        event_count: 1,
                        kind,
                        storm_triggered: false,
                    },
                    false,
                )
                .await;
        }

        Ok(self.shared.handle.latest_snapshot())
    }

    /// 窗口切回焦点时立即执行兜底校验与重扫（绕过防抖窗口；已停止实例拒绝执行）
    pub async fn on_window_focus(&self) -> Result<RepoSnapshot, AppError> {
        self.run_immediate_validation(WatchEventKind::FocusValidation)
            .await
    }

    /// 手动刷新入口：立即执行纯只读重扫并返回最新权威快照（已停止实例拒绝执行）
    pub async fn trigger_manual_refresh(&self) -> Result<RepoSnapshot, AppError> {
        self.run_immediate_validation(WatchEventKind::ManualRefresh)
            .await
    }

    async fn run_immediate_validation(
        &self,
        kind: WatchEventKind,
    ) -> Result<RepoSnapshot, AppError> {
        self.shared.ensure_running_for_action()?;
        let _scan_guard = self.shared.scan_mutex.lock().await;
        self.shared.ensure_running_for_action()?;

        if let Err(drift_msg) = self.shared.verify_identity_async().await {
            self.shared.record_drift_and_stop(drift_msg);
            return self
                .shared
                .ensure_running_for_action()
                .map(|()| self.shared.handle.latest_snapshot());
        }

        let mut pre_scan_probe = match self.shared.probe_repo_state_async().await {
            Ok(probe) => probe,
            Err(ProbeError::IdentityDrifted(msg)) => {
                self.shared.record_drift_and_stop(msg);
                return self
                    .shared
                    .ensure_running_for_action()
                    .map(|()| self.shared.handle.latest_snapshot());
            }
            Err(ProbeError::Cancelled) => {
                return self
                    .shared
                    .ensure_running_for_action()
                    .map(|()| self.shared.handle.latest_snapshot());
            }
            Err(ProbeError::Failed(err)) => {
                self.shared
                    .metrics
                    .scan_errors
                    .fetch_add(1, Ordering::SeqCst);
                self.shared.record_transient_failure(kind);
                return Err(err);
            }
        };

        let absorbed = {
            let mut pending = lock_mutex(&self.shared.pending);
            take_pending_batch_locked(&mut pending)
        };
        let failure_fallback_kind = if let Some(batch) = absorbed {
            self.shared
                .metrics
                .coalesced_events
                .fetch_add(batch.event_count as u64, Ordering::SeqCst);
            if batch.storm_triggered {
                self.shared
                    .metrics
                    .storm_coalesces
                    .fetch_add(1, Ordering::SeqCst);
            }
            batch.kind
        } else {
            WatchEventKind::Worktree
        };

        self.shared
            .metrics
            .raw_events_received
            .fetch_add(1, Ordering::SeqCst);
        self.shared
            .metrics
            .accepted_events
            .fetch_add(1, Ordering::SeqCst);
        self.shared
            .metrics
            .scans_triggered
            .fetch_add(1, Ordering::SeqCst);
        match kind {
            WatchEventKind::FocusValidation => {
                self.shared
                    .metrics
                    .focus_validations
                    .fetch_add(1, Ordering::SeqCst);
            }
            WatchEventKind::ManualRefresh => {
                self.shared
                    .metrics
                    .manual_refreshes
                    .fetch_add(1, Ordering::SeqCst);
            }
            WatchEventKind::GitMetadata | WatchEventKind::Worktree => {
                self.shared
                    .metrics
                    .debounced_scans
                    .fetch_add(1, Ordering::SeqCst);
            }
        }
        self.shared.metrics.set_last_event_kind(kind);

        match self.shared.run_refresh_snapshot().await {
            Ok(snapshot) => match self
                .shared
                .reconcile_newly_tracked_paths(&mut pre_scan_probe, snapshot, false)
                .await
            {
                Ok(final_snap) => {
                    self.shared.commit_published_probe(pre_scan_probe);
                    Ok(final_snap)
                }
                Err(ProbeError::IdentityDrifted(msg)) => {
                    self.shared.record_drift_and_stop(msg);
                    self.shared
                        .ensure_running_for_action()
                        .map(|()| self.shared.handle.latest_snapshot())
                }
                Err(ProbeError::Cancelled) => self
                    .shared
                    .ensure_running_for_action()
                    .map(|()| self.shared.handle.latest_snapshot()),
                Err(ProbeError::Failed(err)) => Err(self
                    .shared
                    .handle_refresh_error(err, failure_fallback_kind)
                    .await),
            },
            Err(err) => Err(self
                .shared
                .handle_refresh_error(err, failure_fallback_kind)
                .await),
        }
    }

    /// 幂等、非阻塞地停止后台监听任务（保留可等待退出信号，确保后续 `stop_and_wait` 仍可真正等待彻底退出）
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.cancel_token.cancel();
        self.shared.wakeup.notify_waiters();
    }

    /// 停止后台监听任务并异步等待后台循环、全部在途阻塞探测与并发扫描彻底退出（即使已先调用 `stop()` 亦有效）
    pub async fn stop_and_wait(&self) {
        self.stop();

        let mut loop_rx = self.loop_exited_rx.clone();
        while !*loop_rx.borrow_and_update() {
            if loop_rx.changed().await.is_err() {
                break;
            }
        }

        let mut probe_rx = self.shared.blocking_probes.subscribe();
        while *probe_rx.borrow_and_update() > 0 {
            if probe_rx.changed().await.is_err() {
                break;
            }
        }

        let task = {
            let mut guard = lock_mutex(&self.task_handle);
            guard.take()
        };
        if let Some(handle) = task {
            let _ = handle.await;
        }

        // 确认所有在途手动刷新/焦点校验/flush 均已释放扫描互斥锁
        let _scan_guard = self.shared.scan_mutex.lock().await;
    }
}

impl Drop for RepoWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}
