use super::*;
impl RepoManager {
    /// 两阶段聚焦或开窗入口（含失败时的精确代次已摘除会话返回值，供 `lib.rs` 执行完整在途资源与 watcher 停机回收）：
    /// - 保留 `requestId` 的纯净请求标识语义，并在单一 `window_bindings -> registry` 锁序临界区内完成交付预期核验、漂移判定与窗口保留位认领（I-R2-P1-01 / P1-04 / P1-05）；
    /// - 匹配通过时仅将交付预期标记为被本次保留位认领而不提前删除，直至 `commit_with_cleanup()` 最终物理身份复核通过才移除；
    /// - 若建窗或 watcher 启动瞬态失败回滚，恢复待交付预期记录供后续重试继续校验。
    pub async fn begin_focus_or_open_repo_with_cleanup(
        self: &Arc<Self>,
        request: WindowFocusRequest,
    ) -> Result<WindowFocusPreparation, Box<FocusOrOpenFailure>> {
        let raw_path = validate_non_empty_path_field(&request.path, "path")
            .map_err(|error| FocusOrOpenFailure::boxed(error, None))?;
        let req_id = validate_non_empty_field(&request.request_id, "requestId")
            .map_err(|error| FocusOrOpenFailure::boxed(error, None))?;
        if request
            .preferred_window_label
            .as_deref()
            .is_some_and(|preferred| preferred.chars().any(char::is_control))
        {
            return Err(FocusOrOpenFailure::boxed(
                AppError::invalid_input("preferredWindowLabel must not contain control characters"),
                None,
            ));
        }

        let input_path = PathBuf::from(&raw_path);
        // RES-R1-P1-02：已认领的 Clone 交付预期持续保护原路径与预期仓库；并发请求等待在途交付完成或失败，超时即拒绝绝不绕过
        const CLAIMED_CLONE_DELIVERY_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
        let wait_deadline = Instant::now() + CLAIMED_CLONE_DELIVERY_WAIT_TIMEOUT;

        loop {
            let input_path_for_resolve = input_path.clone();
            let resolved_probe = tokio::task::spawn_blocking(move || {
                let abs_input = if input_path_for_resolve.is_absolute() {
                    Some(input_path_for_resolve.clone())
                } else {
                    std::env::current_dir()
                        .ok()
                        .map(|cwd| cwd.join(&input_path_for_resolve))
                };
                let canonical_res = resolve_canonical_repo_paths(&input_path_for_resolve);
                (abs_input, canonical_res)
            })
            .await
            .map_err(|err| {
                FocusOrOpenFailure::boxed(
                    AppError::internal_error(format!(
                        "Failed joining canonical repository path resolution task: {err}"
                    )),
                    None,
                )
            })?;

            let (abs_input, canonical_outcome) = resolved_probe;
            let canonical = match canonical_outcome {
                Ok(canonical) => canonical,
                Err(resolve_err) => {
                    // RES-R1-P1-02：无论交付预期是否已被其他保留位认领，路径失效时均拒绝放行；仅在未被认领时消费条目并摘除原会话
                    let watcher_mgr = self.effective_watcher_registry();
                    let drift_cleanup = {
                        let mut bindings = lock_mutex(&self.window_bindings);
                        self.prune_stale_clone_deliveries_locked(&mut bindings);
                        let matched_idx =
                            bindings.pending_clone_deliveries.iter().position(|entry| {
                                entry.matches_input_paths(&input_path, abs_input.as_deref(), None)
                            });
                        if let Some(idx) = matched_idx {
                            let unclaimed_and_idle = bindings.pending_clone_deliveries[idx]
                                .claimed_by_reservation_id
                                .is_none()
                                && !bindings.opening_by_repo.contains_key(
                                    &bindings.pending_clone_deliveries[idx].expected_repo_id,
                                );
                            if unclaimed_and_idle {
                                let delivery = bindings.pending_clone_deliveries.remove(idx);
                                let plan = self.detach_repo_session_while_bindings_locked(
                                    &mut bindings,
                                    &delivery.expected_repo_id,
                                    Some(delivery.session_generation),
                                    &watcher_mgr,
                                );
                                let notify = bindings.signal_state_change_locked();
                                Some((delivery, plan, Some(notify)))
                            } else {
                                let delivery = bindings.pending_clone_deliveries[idx].clone();
                                Some((delivery, None, None))
                            }
                        } else {
                            None
                        }
                    };
                    if let Some((delivery, plan, notify)) = drift_cleanup {
                        if let Some(n) = notify {
                            n.notify_waiters();
                        }
                        let closed_session = plan.map(Self::finalize_detached_repo_session);
                        return Err(FocusOrOpenFailure::boxed(
                            AppError::stale_state(
                                format!(
                                    "Clone delivery target path became invalid before window open for repo '{}': {}",
                                    delivery.expected_repo_id, resolve_err.message
                                ),
                                Some(req_id),
                                None,
                                None,
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "clone_delivery_repo_id_mismatch",
                                "expectedRepoId": delivery.expected_repo_id,
                                "operationId": delivery.operation_id,
                                "cloneGeneration": delivery.clone_generation,
                                "sessionGeneration": delivery.session_generation,
                                "physicalIdentityDrifted": true,
                            }))
                            .sanitize(),
                            closed_session,
                        ));
                    }
                    return Err(FocusOrOpenFailure::boxed(resolve_err, None));
                }
            };

            let repo_id = derive_repo_id(&canonical.git_dir);
            let canonical_worktree_path = canonical_path_to_string(&canonical.worktree_root);
            let canonical_git_dir_path = canonical_path_to_string(&canonical.git_dir);

            enum FocusSlotDecision {
                CloneDeliveryDrifted {
                    delivery: ExpectedCloneDelivery,
                    physical_match: bool,
                    plan: Option<DetachRepoPlan>,
                    notify: Option<Arc<Notify>>,
                },
                WaitClaimedCloneDelivery {
                    delivery: ExpectedCloneDelivery,
                    state_rx: watch::Receiver<u64>,
                },
                ExistingWindow(String),
                ConcurrentReservation(OpenReservation),
                ReservedNew {
                    window_label: String,
                    reservation_id: u64,
                    claimed_clone_delivery: Option<ExpectedCloneDelivery>,
                },
            }

            let watcher_mgr = self.effective_watcher_registry();
            let decision = {
                let mut state = lock_mutex(&self.window_bindings);
                self.prune_stale_clone_deliveries_locked(&mut state);

                // RES-R1-P1-02 / I-R2-P1-01 / P1-04 / P1-05：匹配任何活跃待交付预期（包括已被并发开窗认领者），杜绝并发绕过替换仓打开
                let matched_delivery_idx =
                    state.pending_clone_deliveries.iter().position(|entry| {
                        entry.matches_input_paths(
                            &input_path,
                            abs_input.as_deref(),
                            Some(&canonical.worktree_root),
                        )
                    });

                if let Some(idx) = matched_delivery_idx {
                    let paths_match = {
                        let delivery = &state.pending_clone_deliveries[idx];
                        delivery.expected_repo_id == repo_id
                            && delivery.canonical_worktree_root == canonical.worktree_root
                            && delivery.canonical_git_dir == canonical.git_dir
                            && delivery.canonical_common_dir == canonical.common_dir
                    };
                    let physical_match = {
                        let delivery = &state.pending_clone_deliveries[idx];
                        canonical.worktree_identity == delivery.worktree_identity
                            && canonical.git_dir_identity == delivery.git_dir_identity
                            && canonical.common_dir_identity == delivery.common_dir_identity
                    };
                    let unclaimed_and_idle = state.pending_clone_deliveries[idx]
                        .claimed_by_reservation_id
                        .is_none()
                        && !state
                            .opening_by_repo
                            .contains_key(&state.pending_clone_deliveries[idx].expected_repo_id);

                    if !paths_match || !physical_match {
                        if unclaimed_and_idle {
                            let delivery = state.pending_clone_deliveries.remove(idx);
                            let plan = self.detach_repo_session_while_bindings_locked(
                                &mut state,
                                &delivery.expected_repo_id,
                                Some(delivery.session_generation),
                                &watcher_mgr,
                            );
                            let notify = state.signal_state_change_locked();
                            FocusSlotDecision::CloneDeliveryDrifted {
                                delivery,
                                physical_match,
                                plan,
                                notify: Some(notify),
                            }
                        } else {
                            // 交付已被另一在途请求认领，但目标路径已漂移：立即拒绝本请求，绝不绕过打开替代仓（保留原认领由原请求提交期一并清理）
                            let delivery = state.pending_clone_deliveries[idx].clone();
                            FocusSlotDecision::CloneDeliveryDrifted {
                                delivery,
                                physical_match,
                                plan: None,
                                notify: None,
                            }
                        }
                    } else if !unclaimed_and_idle {
                        // 目标路径与物理身份仍合法，但前序请求正认领此交付：订阅状态变更后有界等待其完成或失败
                        let delivery = state.pending_clone_deliveries[idx].clone();
                        let state_rx = state.commit_seq_tx.subscribe();
                        FocusSlotDecision::WaitClaimedCloneDelivery { delivery, state_rx }
                    } else {
                        // 校验通过且空闲：认领但不删除，保留至 `commit_with_cleanup()` 最终提交成功才移除
                        let window_label =
                            state.allocate_window_label(request.preferred_window_label.as_deref());
                        state.next_reservation_id = state.next_reservation_id.saturating_add(1);
                        let reservation_id = state.next_reservation_id;
                        state.opening_by_repo.insert(
                            repo_id.clone(),
                            OpenReservation {
                                reservation_id,
                                repo_id: repo_id.clone(),
                                window_label: window_label.clone(),
                                canonical_worktree_path: canonical_worktree_path.clone(),
                                canonical_git_dir_path: canonical_git_dir_path.clone(),
                            },
                        );
                        state
                            .reserved_windows
                            .insert(window_label.clone(), repo_id.clone());
                        state.pending_clone_deliveries[idx].claimed_by_reservation_id =
                            Some(reservation_id);
                        let claimed = state.pending_clone_deliveries[idx].clone();
                        FocusSlotDecision::ReservedNew {
                            window_label,
                            reservation_id,
                            claimed_clone_delivery: Some(claimed),
                        }
                    }
                } else if let Some(existing_label) = state.window_label_for_repo_locked(&repo_id) {
                    FocusSlotDecision::ExistingWindow(existing_label)
                } else if let Some(existing_res) = state.opening_by_repo.get(&repo_id).cloned() {
                    FocusSlotDecision::ConcurrentReservation(existing_res)
                } else {
                    let window_label =
                        state.allocate_window_label(request.preferred_window_label.as_deref());
                    state.next_reservation_id = state.next_reservation_id.saturating_add(1);
                    let reservation_id = state.next_reservation_id;
                    state.opening_by_repo.insert(
                        repo_id.clone(),
                        OpenReservation {
                            reservation_id,
                            repo_id: repo_id.clone(),
                            window_label: window_label.clone(),
                            canonical_worktree_path: canonical_worktree_path.clone(),
                            canonical_git_dir_path: canonical_git_dir_path.clone(),
                        },
                    );
                    state
                        .reserved_windows
                        .insert(window_label.clone(), repo_id.clone());
                    FocusSlotDecision::ReservedNew {
                        window_label,
                        reservation_id,
                        claimed_clone_delivery: None,
                    }
                }
            };

            match decision {
                FocusSlotDecision::WaitClaimedCloneDelivery {
                    delivery,
                    mut state_rx,
                } => {
                    let remaining = wait_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(FocusOrOpenFailure::boxed(
                            AppError::stale_state(
                                format!(
                                    "Timed out waiting for in-flight clone delivery open for repo '{}' (op '{}')",
                                    delivery.expected_repo_id, delivery.operation_id
                                ),
                                Some(req_id),
                                None,
                                None,
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "clone_delivery_in_flight_timeout",
                                "expectedRepoId": delivery.expected_repo_id,
                                "operationId": delivery.operation_id,
                                "cloneGeneration": delivery.clone_generation,
                                "sessionGeneration": delivery.session_generation,
                            }))
                            .sanitize(),
                            None,
                        ));
                    }
                    match tokio::time::timeout(remaining, state_rx.changed()).await {
                        Ok(Ok(())) => continue,
                        Ok(Err(_)) | Err(_) => {
                            return Err(FocusOrOpenFailure::boxed(
                                AppError::stale_state(
                                    format!(
                                        "Timed out waiting for in-flight clone delivery open for repo '{}' (op '{}')",
                                        delivery.expected_repo_id, delivery.operation_id
                                    ),
                                    Some(req_id),
                                    None,
                                    None,
                                )
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "clone_delivery_in_flight_timeout",
                                    "expectedRepoId": delivery.expected_repo_id,
                                    "operationId": delivery.operation_id,
                                    "cloneGeneration": delivery.clone_generation,
                                    "sessionGeneration": delivery.session_generation,
                                }))
                                .sanitize(),
                                None,
                            ));
                        }
                    }
                }
                FocusSlotDecision::CloneDeliveryDrifted {
                    delivery,
                    physical_match,
                    plan,
                    notify,
                } => {
                    if let Some(n) = notify {
                        n.notify_waiters();
                    }
                    let closed_session = plan.map(Self::finalize_detached_repo_session);
                    return Err(FocusOrOpenFailure::boxed(
                        AppError::stale_state(
                            format!(
                                "Clone delivery repository identity drifted before window open: expected repo '{}' (op '{}'), actual repo '{}' (physical_match={})",
                                delivery.expected_repo_id,
                                delivery.operation_id,
                                repo_id,
                                physical_match
                            ),
                            Some(req_id),
                            None,
                            None,
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "clone_delivery_repo_id_mismatch",
                            "expectedRepoId": delivery.expected_repo_id,
                            "actualRepoId": repo_id,
                            "operationId": delivery.operation_id,
                            "cloneGeneration": delivery.clone_generation,
                            "sessionGeneration": delivery.session_generation,
                            "physicalIdentityDrifted": !physical_match,
                        }))
                        .sanitize(),
                        closed_session,
                    ));
                }
                FocusSlotDecision::ConcurrentReservation(res) => {
                    return Ok(WindowFocusPreparation::ReservedConcurrent {
                        response: WindowFocusResponse {
                            outcome: WindowFocusOutcome::ReservedConcurrent,
                            window_label: res.window_label,
                            repo_id: res.repo_id,
                            canonical_worktree_path: res.canonical_worktree_path,
                            canonical_git_dir_path: res.canonical_git_dir_path,
                            snapshot: None,
                        },
                    });
                }
                FocusSlotDecision::ExistingWindow(existing_label) => {
                    let (handle, snapshot) = self
                        .open_repo_handle_with_expected_identity(canonical, None)
                        .await
                        .map_err(|error| FocusOrOpenFailure::boxed(error, None))?;
                    return Ok(WindowFocusPreparation::FocusedExisting {
                        response: WindowFocusResponse {
                            outcome: WindowFocusOutcome::FocusedExisting,
                            window_label: existing_label,
                            repo_id: handle.repo_id().to_string(),
                            canonical_worktree_path,
                            canonical_git_dir_path,
                            snapshot: Some(snapshot),
                        },
                        handle,
                    });
                }
                FocusSlotDecision::ReservedNew {
                    window_label,
                    reservation_id,
                    claimed_clone_delivery,
                } => {
                    let mut reservation_guard = OpenReservationGuard {
                        window_bindings: &self.window_bindings,
                        repo_id: repo_id.clone(),
                        window_label: window_label.clone(),
                        reservation_id,
                        disarmed: false,
                    };

                    let had_existing_handle = self.get_handle(&repo_id).is_ok();
                    let (handle, snapshot) = match self
                        .open_repo_handle_with_expected_identity(canonical.clone(), None)
                        .await
                    {
                        Ok(pair) => pair,
                        Err(error) => {
                            if let Some(delivery) = claimed_clone_delivery {
                                if error.code == AppErrorCode::StaleState {
                                    let watcher_mgr = self.effective_watcher_registry();
                                    let (plan, notify) = {
                                        let mut state = lock_mutex(&self.window_bindings);
                                        if state
                                            .opening_by_repo
                                            .get(&repo_id)
                                            .is_some_and(|rec| rec.reservation_id == reservation_id)
                                        {
                                            state.opening_by_repo.remove(&repo_id);
                                        }
                                        if state
                                            .reserved_windows
                                            .get(&window_label)
                                            .is_some_and(|owner| owner == &repo_id)
                                        {
                                            state.reserved_windows.remove(&window_label);
                                        }
                                        state.pending_clone_deliveries.retain(|entry| {
                                            !(entry.operation_id == delivery.operation_id
                                                && entry.clone_generation
                                                    == delivery.clone_generation
                                                && entry.expected_repo_id
                                                    == delivery.expected_repo_id
                                                && entry.session_generation
                                                    == delivery.session_generation)
                                        });
                                        reservation_guard.disarm();
                                        let plan = self.detach_repo_session_while_bindings_locked(
                                            &mut state,
                                            &delivery.expected_repo_id,
                                            Some(delivery.session_generation),
                                            &watcher_mgr,
                                        );
                                        let notify = state.signal_state_change_locked();
                                        (plan, notify)
                                    };
                                    notify.notify_waiters();
                                    let closed = plan.map(Self::finalize_detached_repo_session);
                                    return Err(FocusOrOpenFailure::boxed(
                                        AppError::stale_state(
                                            format!(
                                                "Clone delivery repository identity drifted during handle open for repo '{}': {}",
                                                delivery.expected_repo_id, error.message
                                            ),
                                            Some(req_id),
                                            error.latest_state_version,
                                            error.latest_index_version,
                                        )
                                        .with_sanitized_details(serde_json::json!({
                                            "reason": "clone_delivery_repo_id_mismatch",
                                            "expectedRepoId": delivery.expected_repo_id,
                                            "actualRepoId": repo_id,
                                            "operationId": delivery.operation_id,
                                            "cloneGeneration": delivery.clone_generation,
                                            "sessionGeneration": delivery.session_generation,
                                            "physicalIdentityDrifted": true,
                                        }))
                                        .sanitize(),
                                        closed,
                                    ));
                                }
                            }
                            return Err(FocusOrOpenFailure::boxed(error, None));
                        }
                    };

                    let pending = PendingWindowOpen {
                        manager: Arc::clone(self),
                        reservation_id,
                        repo_id,
                        window_label,
                        canonical,
                        canonical_worktree_path,
                        canonical_git_dir_path,
                        handle,
                        snapshot,
                        opened_fresh_handle: !had_existing_handle,
                        claimed_clone_delivery,
                        settled: false,
                    };
                    reservation_guard.disarm();
                    return Ok(WindowFocusPreparation::ReservedNew(pending));
                }
            }
        }
    }
}
impl RepoManager {
    /// 两阶段聚焦或开窗入口（向后兼容签名，失败时自动等待已摘除会话的 watcher 停机）
    pub async fn begin_focus_or_open_repo(
        self: &Arc<Self>,
        request: WindowFocusRequest,
    ) -> Result<WindowFocusPreparation, AppError> {
        match self.begin_focus_or_open_repo_with_cleanup(request).await {
            Ok(prep) => Ok(prep),
            Err(failure) => {
                let FocusOrOpenFailure {
                    error,
                    closed_session,
                } = *failure;
                if let Some(closed) = closed_session {
                    closed.wait_for_watcher_stop().await;
                }
                Err(error)
            }
        }
    }
}
impl RepoManager {
    /// 按仓库路径聚焦已有窗口或开启新仓库窗口（无真实 Webview 建窗步骤的同步收敛入口，兼容既有调用方）：
    /// - 保留原始路径不裁剪（P1-10），首次解析冻结规范身份并在提交前复核（P1-02）；
    /// - 同仓已绑定窗口时返回 `FocusedExisting`；并发打开中返回 `ReservedConcurrent`；
    /// - 打开失败、身份漂移或任务取消时自动回收保留位与未引用句柄，绝不留僵尸条目或脏最近记录。
    pub async fn focus_or_open_repo_async(
        &self,
        request: WindowFocusRequest,
    ) -> Result<WindowFocusResponse, AppError> {
        self.focus_or_open_repo_with_hook(request, None::<fn() -> std::future::Ready<()>>)
            .await
    }
}
