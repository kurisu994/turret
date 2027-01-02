use super::*;
impl RepoHandle {
    /// 在串行写队列内执行强制恢复重扫：校验仓库身份、重读真实盘面、清除 `needs_recovery`、单调推进版本并广播
    pub async fn recover_snapshot(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Repository recovery scan cancelled before acquiring write queue",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        let _active_counter =
            ActiveWriteCounterGuard::enter(Arc::clone(&self.coordinator.active_write_count));
        let _write_guard = self.coordinator.write_mutex.lock().await;

        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Repository recovery scan cancelled after acquiring write queue",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        self.recover_snapshot_locked(cancel).await
    }
}
impl RepoHandle {
    pub(super) async fn run_supervised_recovery(
        self: Arc<Self>,
        expected_trigger_epoch: u64,
        _active_counter: ActiveWriteCounterGuard,
    ) {
        let _write_guard = self.coordinator.write_mutex.lock().await;
        let still_needs = {
            let guard = lock_mutex(&self.state);
            guard.recovery.needs_recovery && guard.publish_epoch == expected_trigger_epoch
        };
        if !still_needs {
            return;
        }
        let _ = self.recover_snapshot_locked(None).await;
    }
}
impl RepoHandle {
    async fn recover_snapshot_locked(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        self.recover_snapshot_locked_with_post_scan_hook(cancel, None)
            .await
    }
}
impl RepoHandle {
    pub(super) async fn recover_snapshot_locked_with_post_scan_hook(
        &self,
        cancel: Option<&CancellationToken>,
        post_scan_hook: Option<PostScanHook>,
    ) -> Result<RepoSnapshot, AppError> {
        if let Err(err) = self.verify_live_worktree_identity_async(None).await {
            let mut guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                guard.recovery.rescan_error = Some(err.message.clone());
            }
            return Err(err);
        }

        let mut simple_guard = SimpleEpochGuard::enter(&self.state, &self.coordinator);
        let (cur_state, cur_index) = self.current_versions();
        let expected_identity = self.frozen_identity();
        let extra_envs = self.git_env_overrides();

        let scan = match scan_repo_snapshot_with_expected_identity_and_envs(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            cur_state.saturating_add(1),
            cur_index,
            &self.env_state,
            &extra_envs,
            cancel,
        )
        .await
        {
            Ok(scan) => scan,
            Err(err) => {
                let (fb_state, fb_index) = {
                    let mut guard = lock_mutex(&self.state);
                    if guard.recovery.needs_recovery {
                        guard.recovery.rescan_error = Some(err.message.clone());
                    }
                    (guard.state_version, guard.index_version)
                };
                return Err(err.with_latest_versions(Some(fb_state), Some(fb_index)));
            }
        };

        if let Err(err) = self.verify_scan_identity(&scan, None) {
            let mut guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                guard.recovery.rescan_error = Some(err.message.clone());
            }
            return Err(err);
        }

        if let Some(hook) = post_scan_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining recovery post-scan test hook: {err}"
                ))
            })?;
        }

        // P1-02：恢复扫描发布快照前必须执行实时规范身份复核，杜绝扫描后漂移快照被发布
        if let Err(err) = self.verify_live_worktree_identity_async(None).await {
            let mut guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                guard.recovery.rescan_error = Some(err.message.clone());
            }
            return Err(err);
        }

        let snapshot = self.publish_forced_rescan_inner(scan, Some(&mut simple_guard), None);
        Ok(snapshot)
    }
}
impl RepoHandle {
    pub(super) async fn sync_disk_state_before_write(
        &self,
        operation_id: &str,
        extra_git_env_overrides: &[(OsString, OsString)],
        cancel: Option<&CancellationToken>,
        post_scan_hook: Option<PostScanHook>,
    ) -> Result<(), AppError> {
        let mut simple_guard = SimpleEpochGuard::enter(&self.state, &self.coordinator);
        let (cur_state, cur_index) = self.current_versions();
        let expected_identity = self.frozen_identity();
        let mut extra_envs = self.git_env_overrides();
        extra_envs.extend(extra_git_env_overrides.iter().cloned());

        let mut scan = scan_repo_snapshot_with_expected_identity_and_envs(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            cur_state.saturating_add(1),
            cur_index,
            &self.env_state,
            &extra_envs,
            cancel,
        )
        .await?;

        self.verify_scan_identity(&scan, Some(operation_id.to_string()))?;

        if let Some(hook) = post_scan_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining pre-write sync post-scan test hook: {err}"
                ))
            })?;
        }

        // P1-02：写前盘面同步发布快照前必须执行实时规范身份复核
        self.verify_live_worktree_identity_async(Some(operation_id.to_string()))
            .await?;

        let publish_plan = {
            let mut guard = lock_mutex(&self.state);
            let index_changed = !scan
                .index_fingerprint
                .content_equals(&guard.latest_index_fingerprint);
            let worktree_changed = scan.worktree_fingerprint != guard.latest_worktree_fingerprint;
            let content_changed = !snapshot_content_equals(&scan.snapshot, &guard.latest_snapshot);

            guard.active_write_epoch = None;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.latest_completed_read_seq = guard.next_read_seq;

            if !index_changed && !worktree_changed && !content_changed {
                simple_guard.disarm();
                (
                    guard.state_version,
                    guard.index_version,
                    guard.publish_epoch,
                    guard.next_read_seq,
                    None,
                )
            } else {
                let next_state_version = guard.state_version.saturating_add(1);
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
                guard.latest_snapshot = scan.snapshot.clone();
                guard.latest_index_fingerprint = scan.index_fingerprint.clone();
                guard.latest_fixed_index_snapshot = scan.fixed_index_snapshot;
                guard.latest_worktree_fingerprint = scan.worktree_fingerprint;
                guard.latest_published_worktree_targets = Arc::clone(&published_targets);
                guard.latest_prepared_worktree_targets.clear();

                simple_guard.disarm();
                (
                    next_state_version,
                    next_index_version,
                    guard.publish_epoch,
                    guard.next_read_seq,
                    Some((scan.index_fingerprint, scan.snapshot, published_targets)),
                )
            }
        };

        let (state_ver, index_ver, epoch, read_seq, maybe_published) = publish_plan;
        if let Some((fp, snapshot, published_targets)) = maybe_published {
            crate::git::reader::record_published_scan_worktree_targets(
                &snapshot,
                &fp,
                &self.canonical_worktree_root,
                &self.canonical_git_dir,
                (*published_targets).clone(),
            );
            self.coordinator
                .sync_watermarks(state_ver, index_ver, epoch, read_seq, Some(&fp));
            self.broadcast_snapshot(snapshot);
        } else {
            self.coordinator
                .sync_watermarks(state_ver, index_ver, epoch, read_seq, None);
        }

        Ok(())
    }
}
impl RepoHandle {
    /// 校验写前/排队阶段的取消信号与会话归属（取消优先于会话过期，确保回执与终态帧一致）
    pub(super) fn check_pre_write_cancel_or_session(
        &self,
        operation_id: &str,
        session_token: Option<&RepoSessionToken>,
        cancel: Option<&CancellationToken>,
        cancel_message: &str,
    ) -> Result<(), AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(operation_id.to_string()),
                cancel_message,
                Some(cur_state),
                Some(cur_index),
            ));
        }
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                let (cur_state, cur_index) = self.current_versions();
                return Err(AppError::stale_state(
                    format!(
                        "仓库会话 '{}'（代次 {}）已关闭或已被新会话替代，拒绝执行旧会话写操作 '{}'",
                        self.repo_id,
                        tok.session_generation(),
                        operation_id
                    ),
                    Some(operation_id.to_string()),
                    Some(cur_state),
                    Some(cur_index),
                ));
            }
        }
        Ok(())
    }
}
