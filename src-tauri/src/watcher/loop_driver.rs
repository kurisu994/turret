use super::*;

pub(super) fn build_tracked_segments_set(handle: &RepoHandle) -> HashSet<Vec<OsString>> {
    let fixed = handle.latest_fixed_index_snapshot();
    fixed
        .entries
        .into_iter()
        .filter_map(|entry| decode_safe_repo_rel_segments(&entry.repo_path).map(|(_, segs)| segs))
        .collect()
}

pub(super) async fn run_watcher_loop(
    shared: WatcherShared,
    startup_settled_tx: watch::Sender<bool>,
    loop_exited_tx: watch::Sender<bool>,
) {
    let exit_guard = LoopExitGuard {
        startup_settled_tx,
        loop_exited_tx,
    };

    // 0. 启动后先在后台执行一次权威快照校验（不阻塞 `RepoWatcher::start` 调用线程，且防止启动前变更被吸收）
    shared.reconcile_startup_if_needed().await;
    exit_guard.mark_startup_settled();

    let poll_interval = shared.config.effective_poll_interval();
    let debounce_window = shared.config.effective_debounce_window();
    let max_debounce_wait = shared.config.effective_max_debounce_wait();
    let storm_threshold = shared.config.effective_storm_threshold();
    let incomplete_rescan_interval = effective_incomplete_rescan_interval(poll_interval);

    let mut next_poll_at = TokioInstant::now() + poll_interval;

    loop {
        if shared.is_stopped_or_session_closed() {
            break;
        }

        let now = TokioInstant::now();

        // 1. 防抖队列已到期：优先消费并执行单次重扫（防止慢盘轮询饿死防抖刷新）
        if matches!(
            inspect_pending_status(&shared.pending, now, debounce_window, max_debounce_wait),
            PendingStatus::Ready
        ) {
            drain_and_scan_if_ready(&shared, false).await;
            next_poll_at = TokioInstant::now() + poll_interval;
            continue;
        }

        // 2. 上次刷新失败的退避重试窗口已到期：重新执行受控重扫以恢复脏状态（P1-11）
        let retry_due = {
            let sync = lock_mutex(&shared.sync_state);
            (sync.dirty_kind.is_some() || !sync.startup_reconciled)
                && sync.next_retry_at.is_some_and(|retry_at| now >= retry_at)
        };
        if retry_due {
            drain_and_scan_if_ready(&shared, true).await;
            next_poll_at = TokioInstant::now() + poll_interval;
            continue;
        }

        // 3. 到达轮询周期：先复核根目录身份，再执行纯只读定向探测（绝不 stat objects/ 与实际 git_dir）
        if now >= next_poll_at {
            let before_epoch = shared.probe_epoch.load(Ordering::SeqCst);
            match shared.probe_repo_state_async().await {
                Ok(current_probe) => {
                    shared.metrics.poll_cycles.fetch_add(1, Ordering::SeqCst);
                    if shared.probe_epoch.load(Ordering::SeqCst) == before_epoch {
                        let poll_now = TokioInstant::now();
                        let pending_empty = lock_mutex(&shared.pending).event_count == 0;
                        let decision = {
                            let mut sync = lock_mutex(&shared.sync_state);
                            let incomplete = current_probe.incomplete;
                            let incomplete_kind = current_probe.incomplete_kind();
                            sync.last_probe_incomplete = incomplete;

                            if let Some(ref published) = sync.published {
                                let diff_from_published = published.detect_change(&current_probe);
                                let diff_from_observed =
                                    sync.observed.as_ref().map_or(diff_from_published, |obs| {
                                        obs.detect_change(&current_probe)
                                    });
                                let in_backoff = sync.next_retry_at.is_some();
                                let last_rescan_at = sync.last_authoritative_rescan_at;
                                sync.observed = Some(current_probe);

                                if let Some(kind) = diff_from_published {
                                    sync.dirty_kind = Some(WatchEventKind::merge_batch_kind(
                                        sync.dirty_kind,
                                        kind,
                                    ));
                                    if !in_backoff
                                        && (diff_from_observed.is_some() || pending_empty)
                                    {
                                        PollDecision::Enqueue(kind)
                                    } else {
                                        PollDecision::NoOp
                                    }
                                } else if incomplete
                                    && !in_backoff
                                    && pending_empty
                                    && poll_now.saturating_duration_since(last_rescan_at)
                                        >= incomplete_rescan_interval
                                {
                                    PollDecision::Enqueue(
                                        incomplete_kind.unwrap_or(WatchEventKind::Worktree),
                                    )
                                } else {
                                    PollDecision::NoOp
                                }
                            } else {
                                sync.observed = Some(current_probe);
                                PollDecision::NoOp
                            }
                        };

                        if let PollDecision::Enqueue(kind) = decision {
                            shared
                                .metrics
                                .raw_events_received
                                .fetch_add(1, Ordering::SeqCst);
                            shared
                                .metrics
                                .accepted_events
                                .fetch_add(1, Ordering::SeqCst);
                            enqueue_accepted_events(
                                &shared.pending,
                                1,
                                kind,
                                storm_threshold,
                                TokioInstant::now(),
                            );
                        }
                    }
                }
                Err(ProbeError::IdentityDrifted(msg)) => {
                    shared.record_drift_and_stop(msg);
                    break;
                }
                Err(ProbeError::Cancelled) => {
                    break;
                }
                Err(ProbeError::Failed(_)) => {
                    shared.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
                    shared.record_transient_failure(WatchEventKind::Worktree);
                }
            }
            next_poll_at = TokioInstant::now() + poll_interval;
            continue;
        }

        // 4. 在独立作用域内先启用 Notify 监听节点再检查全部到期点，彻底消除丢唤醒竞态
        enum WaitAction {
            ScanPending,
            RetryDirty,
            Slept,
        }

        let action = {
            let notified = shared.wakeup.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();

            if shared.is_stopped_or_session_closed() {
                break;
            }

            let check_now = TokioInstant::now();
            let retry_at = {
                let sync = lock_mutex(&shared.sync_state);
                if sync.dirty_kind.is_some() || !sync.startup_reconciled {
                    sync.next_retry_at
                } else {
                    None
                }
            };

            match inspect_pending_status(
                &shared.pending,
                check_now,
                debounce_window,
                max_debounce_wait,
            ) {
                PendingStatus::Ready => WaitAction::ScanPending,
                PendingStatus::WaitUntil(debounce_deadline) => {
                    if retry_at.is_some_and(|t| check_now >= t) {
                        WaitAction::RetryDirty
                    } else {
                        let mut wait_until = next_poll_at.min(debounce_deadline);
                        if let Some(t) = retry_at {
                            wait_until = wait_until.min(t);
                        }
                        let _ = tokio::time::timeout_at(wait_until, notified).await;
                        WaitAction::Slept
                    }
                }
                PendingStatus::Idle => {
                    if retry_at.is_some_and(|t| check_now >= t) {
                        WaitAction::RetryDirty
                    } else {
                        let wait_until = retry_at.map_or(next_poll_at, |t| next_poll_at.min(t));
                        let _ = tokio::time::timeout_at(wait_until, notified).await;
                        WaitAction::Slept
                    }
                }
            }
        };

        match action {
            WaitAction::ScanPending => {
                drain_and_scan_if_ready(&shared, false).await;
                next_poll_at = TokioInstant::now() + poll_interval;
            }
            WaitAction::RetryDirty => {
                drain_and_scan_if_ready(&shared, true).await;
                next_poll_at = TokioInstant::now() + poll_interval;
            }
            WaitAction::Slept => {}
        }
    }
}

pub(super) async fn drain_and_scan_if_ready(shared: &WatcherShared, allow_dirty_retry: bool) {
    let needs_startup_retry = {
        let sync = lock_mutex(&shared.sync_state);
        !sync.startup_reconciled
    };
    if needs_startup_retry && allow_dirty_retry {
        let has_pending = lock_mutex(&shared.pending).event_count > 0;
        if !has_pending {
            shared.reconcile_startup_if_needed().await;
            return;
        }
    }

    let _scan_guard = shared.scan_mutex.lock().await;
    if shared.is_stopped_or_session_closed() {
        return;
    }

    let maybe_batch = {
        let mut guard = lock_mutex(&shared.pending);
        take_pending_batch_locked(&mut guard)
    };
    if let Some(mut batch) = maybe_batch {
        let prior_dirty = lock_mutex(&shared.sync_state).dirty_kind;
        if let Some(dirty_kind) = prior_dirty {
            batch.kind = WatchEventKind::merge_batch_kind(Some(dirty_kind), batch.kind);
        }
        let _ = shared.execute_debounced_batch_locked(batch, true).await;
    } else if allow_dirty_retry {
        let dirty_kind = lock_mutex(&shared.sync_state).dirty_kind;
        if let Some(kind) = dirty_kind {
            let _ = shared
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
    }
}
