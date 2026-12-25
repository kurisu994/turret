use super::*;
impl RepoManager {
    /// 在已持有 `window_bindings` 锁的临界区内原子摘除句柄、先标记会话失效、同步清理同代次待交付预期并按精确 `session_generation` 摘除对应 watcher：
    /// 锁序严格为 `window_bindings -> registry -> watcher_mgr.watchers`，绝不在任何锁内执行 `stop()` 或清理回调（I-R2-P1-01）。
    pub(super) fn detach_repo_session_while_bindings_locked(
        &self,
        bindings: &mut WindowBindingState,
        repo_id: &str,
        expected_generation: Option<u64>,
        watcher_mgr: &crate::watcher::WatcherManager,
    ) -> Option<DetachRepoPlan> {
        let mut map = lock_mutex(&self.registry);
        if let Some(expected_gen) = expected_generation {
            let matches = map
                .get(repo_id)
                .and_then(|slot| slot.get())
                .is_some_and(|handle| handle.session_generation() == expected_gen);
            if !matches {
                return None;
            }
        }
        let removed_slot = map.remove(repo_id)?;
        let handle = removed_slot.get().cloned();
        let (session_generation, session_token) = match handle.as_ref() {
            Some(h) => {
                let token = h.mark_session_closed();
                (token.session_generation(), Some(token))
            }
            None => (0, None),
        };
        // 原 Clone 交付会话一旦被摘除/关闭，同步在已持有的 `window_bindings` 锁内清理归属该 `(repo_id, session_generation)` 的待交付预期记录，
        // 绝不再次获取外层锁导致锁序反转，也绝不残留干扰后续普通路径打开或重开后的新代次会话（I-R2-P1-01 / I-R2-P1-04）
        bindings.pending_clone_deliveries.retain(|entry| {
            !(entry.expected_repo_id == repo_id
                && (session_generation == 0 || entry.session_generation == session_generation))
        });
        bindings.commit_seq_tx.send_modify(|seq| {
            *seq = seq.saturating_add(1);
        });
        let watcher = if session_generation > 0 {
            watcher_mgr.take_watcher_for_session(repo_id, session_generation)
        } else {
            None
        };
        Some(DetachRepoPlan {
            repo_id: repo_id.to_string(),
            session_generation,
            session_token,
            handle,
            watcher,
        })
    }
}
impl RepoManager {
    /// 在已持有 `window_bindings` 锁的前提下，按 `window_bindings -> registry` 统一锁序淘汰已失效（原会话已关闭、已被新代次取代、或已绑定窗口）的待交付预期记录（I-R2-P1-01 / I-R2-P1-04）
    pub(super) fn prune_stale_clone_deliveries_locked(&self, bindings: &mut WindowBindingState) {
        if bindings.pending_clone_deliveries.is_empty() {
            return;
        }
        let reg = lock_mutex(&self.registry);
        bindings.pending_clone_deliveries.retain(|entry| {
            let session_still_current = reg
                .get(&entry.expected_repo_id)
                .and_then(|slot| slot.get())
                .is_some_and(|h| {
                    h.is_session_active() && h.session_generation() == entry.session_generation
                });
            let unbound = !bindings
                .repo_to_windows
                .contains_key(&entry.expected_repo_id);
            let claim_alive = entry.claimed_by_reservation_id.is_none_or(|res_id| {
                bindings
                    .opening_by_repo
                    .get(&entry.expected_repo_id)
                    .is_some_and(|rec| rec.reservation_id == res_id)
            });
            session_still_current && unbound && claim_alive
        });
    }
}
impl RepoManager {
    /// 锁外完成关仓收尾：同步协调器水位、清理该仓图片预览租约、非阻塞触发已摘除的具体 watcher 停止并返回 `ClosedRepoSession`
    pub(super) fn finalize_detached_repo_session(plan: DetachRepoPlan) -> ClosedRepoSession {
        if let Some(ref handle) = plan.handle {
            handle.sync_watermarks_to_coordinator();
        }
        let _ = crate::git::reader::release_image_previews_for_repo(&plan.repo_id);
        if let Some(ref watcher) = plan.watcher {
            watcher.stop();
        }
        ClosedRepoSession {
            repo_id: plan.repo_id,
            session_generation: plan.session_generation,
            session_token: plan.session_token,
            handle: plan.handle,
            watcher: plan.watcher,
        }
    }
}
impl RepoManager {
    /// 一次性原子关闭指定仓库并返回 `ClosedRepoSession`（P1-05 / P1-07）：
    /// 在单一临界区内解绑该仓全部窗口、先原子标记会话失效、摘除句柄并按精确 `session_generation` 摘除对应 watcher 实例；
    /// 锁外同步水位、清理图片预览并触发具体 watcher 停止，调用方可在锁外 `wait_for_watcher_stop().await`，绝不误伤重开后的新 watcher。
    pub fn close_repo_session(&self, repo_id: &str) -> Option<ClosedRepoSession> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let plan = {
            let mut bindings = lock_mutex(&self.window_bindings);
            bindings.unbind_all_for_repo_locked(trimmed);
            self.detach_repo_session_while_bindings_locked(
                &mut bindings,
                trimmed,
                None,
                &watcher_mgr,
            )
        }?;
        Some(Self::finalize_detached_repo_session(plan))
    }
}
impl RepoManager {
    /// 从打开注册表中移除指定仓库句柄（返回是否实际移除了条目）：
    /// 内部委托 `close_repo_session` 完成会话失效、窗口解绑、按精确代次摘除 watcher 与图片预览清理；
    /// 持久协调表中的同仓写队列 `write_mutex` 与单调版本水位绝不丢弃。
    pub fn close_repo(&self, repo_id: &str) -> bool {
        self.close_repo_session(repo_id).is_some()
    }
}
impl RepoManager {
    /// 将窗口标签绑定到指定仓库 `repo_id`；若该窗口此前绑定了另一旧仓且旧仓不再被任何窗口或并发保留位引用，
    /// 在同一临界区内原子摘除旧仓句柄、使旧会话失效并按精确代次摘除旧仓 watcher，返回 `Some(ClosedRepoSession)`（P1-03 / P1-05）。
    pub fn bind_window_repo_and_release_previous(
        &self,
        window_label: &str,
        repo_id: &str,
    ) -> Option<ClosedRepoSession> {
        let label = window_label.trim();
        let repo = repo_id.trim();
        if label.is_empty() || repo.is_empty() {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let plan = {
            let mut bindings = lock_mutex(&self.window_bindings);
            let unreferenced_prev = bindings.bind_locked(label, repo)?;
            self.detach_repo_session_while_bindings_locked(
                &mut bindings,
                &unreferenced_prev,
                None,
                &watcher_mgr,
            )
        }?;
        Some(Self::finalize_detached_repo_session(plan))
    }
}
impl RepoManager {
    /// 将窗口标签绑定到指定仓库 `repo_id`（若原旧仓失去最后引用将同步原子释放旧仓句柄与旧代次 watcher）
    pub fn bind_window_repo(&self, window_label: &str, repo_id: &str) {
        let _ = self.bind_window_repo_and_release_previous(window_label, repo_id);
    }
}
impl RepoManager {
    /// 解除指定窗口标签的仓库绑定，返回原绑定的 `repo_id`（不关闭对应仓库）
    pub fn unbind_window(&self, window_label: &str) -> Option<String> {
        let label = window_label.trim();
        if label.is_empty() {
            return None;
        }
        let mut bindings = lock_mutex(&self.window_bindings);
        bindings.unbind_locked(label).map(|(repo_id, _)| repo_id)
    }
}
impl RepoManager {
    /// 查询当前绑定到指定 `repo_id` 的窗口标签（多窗绑定时按绑定顺序返回首个窗口）
    pub fn window_label_for_repo(&self, repo_id: &str) -> Option<String> {
        let repo = repo_id.trim();
        if repo.is_empty() {
            return None;
        }
        let bindings = lock_mutex(&self.window_bindings);
        bindings.window_label_for_repo_locked(repo)
    }
}
impl RepoManager {
    /// 按窗口标签同步查询当前已提交绑定的仓库 `repo_id`（P1-04）
    pub fn repo_id_for_window(&self, window_label: &str) -> Option<String> {
        let label = window_label.trim();
        if label.is_empty() {
            return None;
        }
        let bindings = lock_mutex(&self.window_bindings);
        bindings.repo_id_for_window_locked(label)
    }
}
impl RepoManager {
    /// 按窗口标签异步查询绑定的仓库 `repo_id`（P1-04）：
    /// 若该窗口正处于两阶段开窗 `ReservedNew` 提交瞬时窗口内，无轮询等待其提交或回滚落定后再返回最终权威结果。
    pub async fn wait_repo_id_for_window(&self, window_label: &str) -> Option<String> {
        let label = window_label.trim();
        if label.is_empty() {
            return None;
        }
        loop {
            let (notify, committed, is_reserved) = {
                let state = lock_mutex(&self.window_bindings);
                let committed = state.repo_id_for_window_locked(label);
                let is_reserved = state.reserved_windows.contains_key(label);
                (Arc::clone(&state.commit_notify), committed, is_reserved)
            };
            if committed.is_some() || !is_reserved {
                return committed;
            }
            let notified = notify.notified();
            let mut pinned = std::pin::pin!(notified);
            pinned.as_mut().enable();
            {
                let state = lock_mutex(&self.window_bindings);
                let committed = state.repo_id_for_window_locked(label);
                let is_reserved = state.reserved_windows.contains_key(label);
                if committed.is_some() || !is_reserved {
                    return committed;
                }
            }
            pinned.await;
        }
    }
}
impl RepoManager {
    /// 按窗口标签直接查询已绑定且仍活跃的共享仓库句柄（P1-04）
    pub fn handle_for_window(&self, window_label: &str) -> Option<Arc<RepoHandle>> {
        let repo_id = self.repo_id_for_window(window_label)?;
        self.get_handle(&repo_id).ok()
    }
}
impl RepoManager {
    /// 按统一锁序 `window_bindings -> registry` 核对指定窗口是否仍绑定到处于活跃状态且代次匹配的仓库会话（供原生显示/聚焦前有效性守卫，RES-R1-P1-03）
    pub fn is_window_bound_to_active_session(
        &self,
        window_label: &str,
        repo_id: &str,
        expected_generation: u64,
    ) -> bool {
        let label = window_label.trim();
        let repo = repo_id.trim();
        if label.is_empty() || repo.is_empty() || expected_generation == 0 {
            return false;
        }
        let bindings = lock_mutex(&self.window_bindings);
        if !bindings
            .window_to_repo
            .get(label)
            .is_some_and(|owner| owner == repo)
        {
            return false;
        }
        let reg = lock_mutex(&self.registry);
        reg.get(repo)
            .and_then(|slot| slot.get())
            .is_some_and(|h| h.is_session_active() && h.session_generation() == expected_generation)
    }
}
impl RepoManager {
    /// 原生窗口显示/聚焦失败或激活前会话失效时的统一回滚入口（RES-R1-P1-03）：
    /// 按 `window_bindings -> registry` 锁序解绑失败窗口，若目标仓已无其他窗口或并发保留位引用则按精确代次摘除会话与 watcher。
    pub fn rollback_window_after_native_activation_failure(
        &self,
        window_label: &str,
        repo_id: &str,
        expected_generation: u64,
    ) -> Option<ClosedRepoSession> {
        let label = window_label.trim();
        let repo = repo_id.trim();
        if label.is_empty() || repo.is_empty() {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let (plan, notify) = {
            let mut bindings = lock_mutex(&self.window_bindings);
            let unreferenced = if bindings
                .window_to_repo
                .get(label)
                .is_some_and(|owner| owner == repo)
            {
                bindings
                    .unbind_locked(label)
                    .is_some_and(|(_, still_ref)| !still_ref)
            } else {
                !bindings.repo_to_windows.contains_key(repo)
                    && !bindings.opening_by_repo.contains_key(repo)
            };
            let plan = if unreferenced && expected_generation > 0 {
                self.detach_repo_session_while_bindings_locked(
                    &mut bindings,
                    repo,
                    Some(expected_generation),
                    &watcher_mgr,
                )
            } else {
                None
            };
            let notify = bindings.signal_state_change_locked();
            (plan, notify)
        };
        notify.notify_waiters();
        plan.map(Self::finalize_detached_repo_session)
    }
}
impl RepoManager {
    /// 在同一原子临界区内完成窗口解绑、最后引用判定、会话失效、句柄与对应代次 watcher 一次性摘除（P1-05）；
    /// 若原仓库仍被其他窗口或开窗保留位引用则返回 `None`，否则返回 `Some(ClosedRepoSession)` 供调用方锁外等待停机。
    pub fn release_window_and_close_session(
        &self,
        window_label: &str,
    ) -> Option<ClosedRepoSession> {
        let label = window_label.trim();
        if label.is_empty() {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let plan = {
            let mut bindings = lock_mutex(&self.window_bindings);
            let (repo_id, still_referenced) = bindings.unbind_locked(label)?;
            if still_referenced {
                return None;
            }
            self.detach_repo_session_while_bindings_locked(
                &mut bindings,
                &repo_id,
                None,
                &watcher_mgr,
            )
        }?;
        Some(Self::finalize_detached_repo_session(plan))
    }
}
impl RepoManager {
    /// 释放指定窗口绑定；仅当其原绑定的 `repo_id` 不再被任何其他窗口引用时原子关闭该仓库并返回 `Some(repo_id)`
    pub fn release_window_and_close_if_unreferenced(&self, window_label: &str) -> Option<String> {
        self.release_window_and_close_session(window_label)
            .map(|session| session.repo_id)
    }
}
impl RepoManager {
    /// 记录 Clone 刚刚成功交付的仓库物理目录身份、操作代次、规范路径与精确会话代次，供随后首次开窗全流程核验（I-R2-P1-01 / I-R2-P1-04 / I-R2-P1-05）：
    /// - 严格按 `(operation_id, clone_generation, expected_repo_id, session_generation)` 归属，绝不因新克隆复用既有 `operation_id` 而误删另一仓库或另一代次的活跃预期。
    pub fn record_clone_delivery_expectation(&self, expectation: CloneDeliveryExpectation) {
        let mut bindings = lock_mutex(&self.window_bindings);
        self.prune_stale_clone_deliveries_locked(&mut bindings);
        bindings.pending_clone_deliveries.retain(|existing| {
            let same_clone_op_instance = existing.operation_id == expectation.operation_id
                && existing.clone_generation == expectation.clone_generation
                && existing.expected_repo_id == expectation.expected_repo_id;
            let same_repo_session = existing.expected_repo_id == expectation.expected_repo_id
                && existing.session_generation == expectation.session_generation;
            !same_clone_op_instance && !same_repo_session
        });
        bindings
            .pending_clone_deliveries
            .push(ExpectedCloneDelivery {
                raw_target_path: expectation.raw_target_path,
                canonical_worktree_root: expectation.canonical_worktree_root,
                canonical_git_dir: expectation.canonical_git_dir,
                canonical_common_dir: expectation.canonical_common_dir,
                expected_repo_id: expectation.expected_repo_id,
                session_generation: expectation.session_generation,
                operation_id: expectation.operation_id,
                clone_generation: expectation.clone_generation,
                worktree_identity: expectation.worktree_identity,
                git_dir_identity: expectation.git_dir_identity,
                common_dir_identity: expectation.common_dir_identity,
                claimed_by_reservation_id: None,
            });
    }
}
impl RepoManager {
    /// 严格按精确 `(repo_id, expected_generation)` 摘除未被任何窗口或并发开窗保留位引用的孤立 Clone 交付会话，
    /// 返回完整 `ClosedRepoSession` 交由上层完成在途任务取消与 watcher 停机等待（I-R2-P1-04：供 Clone 登记漂移路径与开窗漂移路径共用）
    pub(crate) fn close_unreferenced_repo_session_for_generation(
        &self,
        repo_id: &str,
        expected_generation: u64,
    ) -> Option<ClosedRepoSession> {
        if expected_generation == 0 {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let plan = {
            let mut bindings = lock_mutex(&self.window_bindings);
            if bindings.repo_to_windows.contains_key(repo_id)
                || bindings.opening_by_repo.contains_key(repo_id)
            {
                return None;
            }
            self.detach_repo_session_while_bindings_locked(
                &mut bindings,
                repo_id,
                Some(expected_generation),
                &watcher_mgr,
            )
        }?;
        Some(Self::finalize_detached_repo_session(plan))
    }
}
