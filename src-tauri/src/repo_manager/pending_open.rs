use super::*;

/// 持有开窗并发保留位的两阶段守卫（覆盖仓库打开、watcher 启动、真实 Webview 建窗及物理身份最终提交全过程，I-R2-P1-04 / I-R2-P1-05）
#[derive(Debug)]
pub struct PendingWindowOpen {
    pub(super) manager: Arc<RepoManager>,
    pub(super) reservation_id: u64,
    pub(super) repo_id: String,
    pub(super) window_label: String,
    pub(super) canonical: CanonicalRepoPaths,
    pub(super) canonical_worktree_path: String,
    pub(super) canonical_git_dir_path: String,
    pub(super) handle: Arc<RepoHandle>,
    pub(super) snapshot: RepoSnapshot,
    /// 本次开窗前该仓库是否尚无已注册句柄（用于失败回滚时判定是否摘除未引用句柄）
    pub(super) opened_fresh_handle: bool,
    /// 若本次开窗承接了一条活跃 Clone 待交付预期，全程携带至 `commit_with_cleanup()` 最终校验并提交后再移除（I-R2-P1-04 / I-R2-P1-05）
    pub(super) claimed_clone_delivery: Option<ExpectedCloneDelivery>,
    pub(super) settled: bool,
}

impl PendingWindowOpen {
    /// 返回本次预备打开的仓库 `repo_id`
    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }

    /// 返回为本次新窗口预留的 `window_label`
    pub fn window_label(&self) -> &str {
        &self.window_label
    }

    /// 返回冻结的规范工作区路径字符串
    pub fn canonical_worktree_path(&self) -> &str {
        &self.canonical_worktree_path
    }

    /// 返回冻结的规范 `.git` 目录路径字符串
    pub fn canonical_git_dir_path(&self) -> &str {
        &self.canonical_git_dir_path
    }

    /// 返回本次打开的共享仓库句柄引用（供调用方启动 watcher）
    pub fn handle(&self) -> &Arc<RepoHandle> {
        &self.handle
    }

    /// 返回本次打开捕获的仓库快照引用
    pub fn snapshot(&self) -> &RepoSnapshot {
        &self.snapshot
    }

    /// 仅提交窗口绑定与交付消费、不立即写入最近打开记录（供 `lib.rs` 先完成原生窗口 `show`/`set_focus` 后再记录最近仓库，并在激活失败时完整回滚，RES-R1-P1-03）。
    /// 提交前复核会话存活、规范路径、三个底层物理目录身份及预约/交付归属。
    pub async fn commit_binding_only_with_cleanup(
        self,
    ) -> Result<WindowFocusResponse, Box<FocusOrOpenFailure>> {
        self.commit_inner(false, None::<fn() -> std::future::Ready<()>>)
            .await
    }

    /// 在 watcher 启动与真实 Webview 建窗全部成功后一次性提交窗口绑定并记录最近打开仓库（含精确代次失败清理返回值，I-R2-P1-04 / I-R2-P1-05 / RES-R1-P1-03）：
    /// - 提交前强制复核会话存活、规范路径及三个底层物理目录身份（`worktree` / `git_dir` / `common_dir`）均未漂移；
    /// - 异步校验完成后，在统一锁序 `window_bindings -> registry` 内重新确认预约 ID、注册句柄、会话代次与交付归属，再提交绑定；
    /// - 若承接 Clone 待交付预期且异步建窗期间发生跨路径或同路径物理替换，立即消费该交付预期、按精确代次摘除原会话并返回 `FocusOrOpenFailure`（含 `ClosedRepoSession`）；
    /// - 仅在最终绑定提交成功时才移除被认领的待交付记录。
    pub async fn commit_with_cleanup(self) -> Result<WindowFocusResponse, Box<FocusOrOpenFailure>> {
        self.commit_inner(true, None::<fn() -> std::future::Ready<()>>)
            .await
    }

    /// 测试专用钩子入口：在异步身份校验完成后、统一提交锁获取前注入并发关仓/撤销竞态，验证提交前二次资格确认（RES-R1-P1-03）
    #[cfg(test)]
    pub(crate) async fn commit_with_cleanup_after_async_verify_hook<F, Fut>(
        self,
        after_verify_hook: F,
    ) -> Result<WindowFocusResponse, Box<FocusOrOpenFailure>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        self.commit_inner(true, Some(after_verify_hook)).await
    }

    async fn commit_inner<F, Fut>(
        mut self,
        record_recent: bool,
        after_verify_hook: Option<F>,
    ) -> Result<WindowFocusResponse, Box<FocusOrOpenFailure>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        if self.handle.is_closed()
            || self
                .claimed_clone_delivery
                .as_ref()
                .is_some_and(|d| self.handle.session_generation() != d.session_generation)
        {
            let (state_ver, index_ver) = self.handle.current_versions();
            let closed = self.rollback_inner(self.claimed_clone_delivery.is_some());
            return Err(FocusOrOpenFailure::boxed(
                AppError::stale_state(
                    format!(
                        "Repository session '{}' closed before window '{}' could be committed",
                        self.repo_id, self.window_label
                    ),
                    None,
                    Some(state_ver),
                    Some(index_ver),
                ),
                closed,
            ));
        }

        if let Err(err) = self.handle.verify_matches_canonical(&self.canonical, None) {
            let closed = self.rollback_inner(self.claimed_clone_delivery.is_some());
            return Err(FocusOrOpenFailure::boxed(err, closed));
        }

        if let Some(delivery) = self.claimed_clone_delivery.clone() {
            let expected_canonical = self.canonical.clone();
            let delivery_probe = tokio::task::spawn_blocking(move || {
                let raw_res = resolve_canonical_repo_paths(&delivery.raw_target_path);
                let canon_res = resolve_canonical_repo_paths(&expected_canonical.worktree_root);
                (raw_res, canon_res)
            })
            .await
            .map_err(|err| {
                let closed = self.rollback_inner(false);
                FocusOrOpenFailure::boxed(
                    AppError::internal_error(format!(
                        "Failed joining clone delivery commit identity verification task: {err}"
                    )),
                    closed,
                )
            })?;

            let (raw_res, canon_res) = delivery_probe;
            let live_match_err: Option<AppError> = match (raw_res, canon_res) {
                (Ok(live_raw), Ok(live_canon)) => {
                    let raw_repo_id = derive_repo_id(&live_raw.git_dir);
                    let canon_repo_id = derive_repo_id(&live_canon.git_dir);
                    let paths_match = raw_repo_id == delivery.expected_repo_id
                        && canon_repo_id == delivery.expected_repo_id
                        && live_raw.worktree_root == delivery.canonical_worktree_root
                        && live_raw.git_dir == delivery.canonical_git_dir
                        && live_raw.common_dir == delivery.canonical_common_dir
                        && live_canon.worktree_root == delivery.canonical_worktree_root
                        && live_canon.git_dir == delivery.canonical_git_dir
                        && live_canon.common_dir == delivery.canonical_common_dir;
                    let physical_match = live_raw.worktree_identity == delivery.worktree_identity
                        && live_raw.git_dir_identity == delivery.git_dir_identity
                        && live_raw.common_dir_identity == delivery.common_dir_identity
                        && live_canon.worktree_identity == delivery.worktree_identity
                        && live_canon.git_dir_identity == delivery.git_dir_identity
                        && live_canon.common_dir_identity == delivery.common_dir_identity;
                    if paths_match && physical_match {
                        None
                    } else {
                        let actual_repo_id = if raw_repo_id != delivery.expected_repo_id {
                            raw_repo_id
                        } else {
                            canon_repo_id
                        };
                        let (cur_state, cur_index) = self.handle.current_versions();
                        Some(
                            AppError::stale_state(
                                format!(
                                    "Clone delivery repository identity drifted during async window creation: expected repo '{}' (op '{}'), actual repo '{}' (physical_match={})",
                                    delivery.expected_repo_id,
                                    delivery.operation_id,
                                    actual_repo_id,
                                    physical_match
                                ),
                                None,
                                Some(cur_state),
                                Some(cur_index),
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "clone_delivery_repo_id_mismatch",
                                "expectedRepoId": delivery.expected_repo_id,
                                "actualRepoId": actual_repo_id,
                                "operationId": delivery.operation_id,
                                "cloneGeneration": delivery.clone_generation,
                                "sessionGeneration": delivery.session_generation,
                                "physicalIdentityDrifted": !physical_match,
                            }))
                            .sanitize(),
                        )
                    }
                }
                (Err(err), _) | (_, Err(err)) => {
                    let (cur_state, cur_index) = self.handle.current_versions();
                    Some(
                        AppError::stale_state(
                            format!(
                                "Clone delivery target path became invalid during async window creation for repo '{}': {}",
                                delivery.expected_repo_id, err.message
                            ),
                            None,
                            Some(cur_state),
                            Some(cur_index),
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
                    )
                }
            };

            if let Some(drift_err) = live_match_err {
                let closed = self.rollback_inner(true);
                return Err(FocusOrOpenFailure::boxed(drift_err, closed));
            }
        } else if let Err(err) = verify_live_canonical_identity_async(
            self.canonical.clone(),
            self.repo_id.clone(),
            None,
            Some(self.handle.current_versions()),
        )
        .await
        {
            let closed = self.rollback_inner(false);
            return Err(FocusOrOpenFailure::boxed(err, closed));
        }

        if let Some(hook) = after_verify_hook {
            hook().await;
        }

        // RES-R1-P1-03：异步校验完成后，在统一锁序 `window_bindings -> registry` 下重新确认预约 ID、注册句柄、会话代次与交付归属，再提交窗口绑定
        let commit_attempt = {
            let mut state = lock_mutex(&self.manager.window_bindings);
            let reg = lock_mutex(&self.manager.registry);

            let reservation_valid = state
                .opening_by_repo
                .get(&self.repo_id)
                .is_some_and(|rec| rec.reservation_id == self.reservation_id);
            let registered_handle = reg.get(&self.repo_id).and_then(|slot| slot.get());
            let session_valid = !self.handle.is_closed()
                && registered_handle.is_some_and(|registered| {
                    Arc::ptr_eq(registered, &self.handle)
                        && registered.is_session_active()
                        && registered.session_generation() == self.handle.session_generation()
                });
            let delivery_valid = match self.claimed_clone_delivery.as_ref() {
                None => true,
                Some(delivery) => {
                    self.handle.session_generation() == delivery.session_generation
                        && state.pending_clone_deliveries.iter().any(|entry| {
                            entry.operation_id == delivery.operation_id
                                && entry.clone_generation == delivery.clone_generation
                                && entry.expected_repo_id == delivery.expected_repo_id
                                && entry.session_generation == delivery.session_generation
                                && entry.claimed_by_reservation_id == Some(self.reservation_id)
                        })
                }
            };

            if !reservation_valid || !session_valid || !delivery_valid {
                drop(reg);
                if state
                    .opening_by_repo
                    .get(&self.repo_id)
                    .is_some_and(|rec| rec.reservation_id == self.reservation_id)
                {
                    state.opening_by_repo.remove(&self.repo_id);
                }
                if state
                    .reserved_windows
                    .get(&self.window_label)
                    .is_some_and(|owner| owner == &self.repo_id)
                {
                    state.reserved_windows.remove(&self.window_label);
                }
                if let Some(ref delivery) = self.claimed_clone_delivery {
                    if !session_valid {
                        state.pending_clone_deliveries.retain(|entry| {
                            !(entry.operation_id == delivery.operation_id
                                && entry.clone_generation == delivery.clone_generation
                                && entry.expected_repo_id == delivery.expected_repo_id
                                && entry.session_generation == delivery.session_generation)
                        });
                    } else {
                        for entry in &mut state.pending_clone_deliveries {
                            if entry.claimed_by_reservation_id == Some(self.reservation_id) {
                                entry.claimed_by_reservation_id = None;
                            }
                        }
                    }
                }
                self.settled = true;
                let notify = state.signal_state_change_locked();
                Err((notify, reservation_valid, session_valid, delivery_valid))
            } else {
                drop(reg);
                state.opening_by_repo.remove(&self.repo_id);
                if state
                    .reserved_windows
                    .get(&self.window_label)
                    .is_some_and(|owner| owner == &self.repo_id)
                {
                    state.reserved_windows.remove(&self.window_label);
                }

                let (outcome, label) = if let Some(existing_label) =
                    state.window_label_for_repo_locked(&self.repo_id)
                {
                    (WindowFocusOutcome::FocusedExisting, existing_label)
                } else {
                    let effective_label = if state.window_to_repo.contains_key(&self.window_label) {
                        state.allocate_window_label(None)
                    } else {
                        self.window_label.clone()
                    };
                    let _ = state.bind_locked(&effective_label, &self.repo_id);
                    (WindowFocusOutcome::OpenedNew, effective_label)
                };
                // 仅在窗口绑定最终提交成功时消费被本次保留位认领的 Clone 待交付记录（I-R2-P1-04）
                if let Some(ref delivery) = self.claimed_clone_delivery {
                    state.pending_clone_deliveries.retain(|entry| {
                        !(entry.operation_id == delivery.operation_id
                            && entry.clone_generation == delivery.clone_generation
                            && entry.expected_repo_id == delivery.expected_repo_id
                            && entry.session_generation == delivery.session_generation)
                    });
                }
                self.settled = true;
                let notify = state.signal_state_change_locked();
                Ok((outcome, label, notify))
            }
        };

        let (final_outcome, final_window_label, notify) = match commit_attempt {
            Ok(tuple) => tuple,
            Err((notify, reservation_valid, session_valid, delivery_valid)) => {
                notify.notify_waiters();
                let (state_ver, index_ver) = self.handle.current_versions();
                return Err(FocusOrOpenFailure::boxed(
                    AppError::stale_state(
                        format!(
                            "Window commit qualification revoked after async verification for repo '{}' window '{}' (reservation_valid={}, session_valid={}, delivery_valid={})",
                            self.repo_id,
                            self.window_label,
                            reservation_valid,
                            session_valid,
                            delivery_valid
                        ),
                        None,
                        Some(state_ver),
                        Some(index_ver),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "window_commit_qualification_revoked",
                        "repoId": self.repo_id,
                        "windowLabel": self.window_label,
                        "reservationValid": reservation_valid,
                        "sessionValid": session_valid,
                        "deliveryValid": delivery_valid,
                    }))
                    .sanitize(),
                    None,
                ));
            }
        };
        notify.notify_waiters();

        // 仅在调用方要求立即记录（且窗口绑定已提交成功）时持久化最近打开记录（遵循 P0-05 绝不覆写损坏书签）
        if record_recent {
            let _ = self.manager.record_recent_repo_async(&self.handle).await;
        }

        Ok(WindowFocusResponse {
            outcome: final_outcome,
            window_label: final_window_label,
            repo_id: self.handle.repo_id().to_string(),
            canonical_worktree_path: self.canonical_worktree_path.clone(),
            canonical_git_dir_path: self.canonical_git_dir_path.clone(),
            snapshot: Some(self.snapshot.clone()),
        })
    }

    /// 在 watcher 启动与真实 Webview 建窗全部成功后一次性提交窗口绑定并记录最近打开仓库（向后兼容入口，失败时自动等待已摘除会话 watcher 停机）
    pub async fn commit(self) -> Result<WindowFocusResponse, AppError> {
        match self.commit_with_cleanup().await {
            Ok(resp) => Ok(resp),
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

    /// 同步回滚开窗保留位：若为瞬态建窗/watcher 失败则恢复待交付预期记录以支持后续重试，绝不写最近记录（I-R2-P1-04）
    pub fn rollback(mut self) -> Option<ClosedRepoSession> {
        self.rollback_inner(false)
    }

    /// 异步回滚开窗保留位并在锁外等待本次对应代次 watcher 彻底退出，绝不写最近记录
    pub async fn rollback_and_wait(mut self) -> Option<ClosedRepoSession> {
        let closed = self.rollback_inner(false);
        if let Some(ref session) = closed {
            session.wait_for_watcher_stop().await;
        }
        closed
    }

    fn rollback_inner(&mut self, consume_and_close_delivery: bool) -> Option<ClosedRepoSession> {
        if self.settled {
            return None;
        }
        self.settled = true;

        let watcher_mgr = self.manager.effective_watcher_registry();
        let target_gen = self.handle.session_generation();
        let (plan, notify) = {
            let mut state = lock_mutex(&self.manager.window_bindings);
            if state
                .opening_by_repo
                .get(&self.repo_id)
                .is_some_and(|rec| rec.reservation_id == self.reservation_id)
            {
                state.opening_by_repo.remove(&self.repo_id);
            }
            if state
                .reserved_windows
                .get(&self.window_label)
                .is_some_and(|owner| owner == &self.repo_id)
            {
                state.reserved_windows.remove(&self.window_label);
            }

            if let Some(ref delivery) = self.claimed_clone_delivery {
                if consume_and_close_delivery {
                    state.pending_clone_deliveries.retain(|entry| {
                        !(entry.operation_id == delivery.operation_id
                            && entry.clone_generation == delivery.clone_generation
                            && entry.expected_repo_id == delivery.expected_repo_id
                            && entry.session_generation == delivery.session_generation)
                    });
                } else {
                    for entry in &mut state.pending_clone_deliveries {
                        if entry.claimed_by_reservation_id == Some(self.reservation_id) {
                            entry.claimed_by_reservation_id = None;
                        }
                    }
                }
            }

            let unreferenced = !state.repo_to_windows.contains_key(&self.repo_id)
                && !state.opening_by_repo.contains_key(&self.repo_id);
            let plan = if unreferenced && (self.opened_fresh_handle || consume_and_close_delivery) {
                let detach_gen = if consume_and_close_delivery {
                    self.claimed_clone_delivery
                        .as_ref()
                        .map_or(target_gen, |d| d.session_generation)
                } else {
                    target_gen
                };
                self.manager.detach_repo_session_while_bindings_locked(
                    &mut state,
                    &self.repo_id,
                    Some(detach_gen),
                    &watcher_mgr,
                )
            } else if unreferenced {
                watcher_mgr
                    .take_watcher_for_session(&self.repo_id, target_gen)
                    .map(|watcher| DetachRepoPlan {
                        repo_id: self.repo_id.clone(),
                        session_generation: target_gen,
                        session_token: None,
                        handle: None,
                        watcher: Some(watcher),
                    })
            } else {
                None
            };
            (plan, state.signal_state_change_locked())
        };
        notify.notify_waiters();

        plan.map(RepoManager::finalize_detached_repo_session)
    }
}

impl Drop for PendingWindowOpen {
    fn drop(&mut self) {
        if !self.settled {
            let _ = self.rollback_inner(false);
        }
    }
}
