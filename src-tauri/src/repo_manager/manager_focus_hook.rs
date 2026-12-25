use super::*;
impl RepoManager {
    pub(super) async fn focus_or_open_repo_with_hook<F, Fut>(
        &self,
        request: WindowFocusRequest,
        after_reserve_hook: Option<F>,
    ) -> Result<WindowFocusResponse, AppError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        let raw_path = validate_non_empty_path_field(&request.path, "path")?;
        let _req_id = validate_non_empty_field(&request.request_id, "requestId")?;
        if request
            .preferred_window_label
            .as_deref()
            .is_some_and(|preferred| preferred.chars().any(char::is_control))
        {
            return Err(AppError::invalid_input(
                "preferredWindowLabel must not contain control characters",
            ));
        }

        let input_path = PathBuf::from(&raw_path);
        let canonical =
            tokio::task::spawn_blocking(move || resolve_canonical_repo_paths(&input_path))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining canonical repository path resolution task: {err}"
                    ))
                })??;

        let repo_id = derive_repo_id(&canonical.git_dir);
        let canonical_worktree_path = canonical_path_to_string(&canonical.worktree_root);
        let canonical_git_dir_path = canonical_path_to_string(&canonical.git_dir);

        enum FocusSlotDecision {
            ExistingWindow(String),
            ConcurrentReservation(OpenReservation),
            ReservedNew {
                window_label: String,
                reservation_id: u64,
            },
        }

        let decision = {
            let mut state = lock_mutex(&self.window_bindings);
            if let Some(existing_label) = state.window_label_for_repo_locked(&repo_id) {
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
                }
            }
        };

        match decision {
            FocusSlotDecision::ConcurrentReservation(res) => Ok(WindowFocusResponse {
                outcome: WindowFocusOutcome::ReservedConcurrent,
                window_label: res.window_label,
                repo_id: res.repo_id,
                canonical_worktree_path: res.canonical_worktree_path,
                canonical_git_dir_path: res.canonical_git_dir_path,
                snapshot: None,
            }),
            FocusSlotDecision::ExistingWindow(existing_label) => {
                let (handle, snapshot) = self
                    .open_repo_handle_with_expected_identity(canonical, None)
                    .await?;
                let _ = self.record_recent_repo_async(&handle).await;
                Ok(WindowFocusResponse {
                    outcome: WindowFocusOutcome::FocusedExisting,
                    window_label: existing_label,
                    repo_id: handle.repo_id().to_string(),
                    canonical_worktree_path,
                    canonical_git_dir_path,
                    snapshot: Some(snapshot),
                })
            }
            FocusSlotDecision::ReservedNew {
                window_label,
                reservation_id,
            } => {
                let mut reservation_guard = OpenReservationGuard {
                    window_bindings: &self.window_bindings,
                    repo_id: repo_id.clone(),
                    window_label: window_label.clone(),
                    reservation_id,
                    disarmed: false,
                };

                if let Some(hook) = after_reserve_hook {
                    hook().await;
                }

                let had_existing_handle = self.get_handle(&repo_id).is_ok();
                let (handle, snapshot) = self
                    .open_repo_handle_with_expected_identity(canonical.clone(), None)
                    .await?;

                // P1-02：提交绑定前再次复核冻结规范身份与实时磁盘身份完全一致，漂移则拒绝并回滚未引用句柄
                if let Err(err) = verify_live_canonical_identity_async(
                    canonical,
                    repo_id.clone(),
                    None,
                    Some(handle.current_versions()),
                )
                .await
                {
                    let watcher_mgr = self.effective_watcher_registry();
                    let target_gen = handle.session_generation();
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
                        reservation_guard.disarm();
                        let unreferenced = !state.repo_to_windows.contains_key(&repo_id)
                            && !state.opening_by_repo.contains_key(&repo_id);
                        let plan = if unreferenced && !had_existing_handle {
                            self.detach_repo_session_while_bindings_locked(
                                &mut state,
                                &repo_id,
                                Some(target_gen),
                                &watcher_mgr,
                            )
                        } else {
                            None
                        };
                        (plan, Arc::clone(&state.commit_notify))
                    };
                    notify.notify_waiters();
                    if let Some(detached) = plan.map(Self::finalize_detached_repo_session) {
                        detached.wait_for_watcher_stop().await;
                    }
                    return Err(err);
                }

                let (final_outcome, final_window_label, notify) = {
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

                    let (outcome, label) = if let Some(existing_label) =
                        state.window_label_for_repo_locked(&repo_id)
                    {
                        (WindowFocusOutcome::FocusedExisting, existing_label)
                    } else {
                        let effective_label = if state.window_to_repo.contains_key(&window_label) {
                            state.allocate_window_label(None)
                        } else {
                            window_label.clone()
                        };
                        let _ = state.bind_locked(&effective_label, &repo_id);
                        (WindowFocusOutcome::OpenedNew, effective_label)
                    };
                    reservation_guard.disarm();
                    (outcome, label, Arc::clone(&state.commit_notify))
                };
                notify.notify_waiters();

                let _ = self.record_recent_repo_async(&handle).await;
                Ok(WindowFocusResponse {
                    outcome: final_outcome,
                    window_label: final_window_label,
                    repo_id: handle.repo_id().to_string(),
                    canonical_worktree_path,
                    canonical_git_dir_path,
                    snapshot: Some(snapshot),
                })
            }
        }
    }
}
