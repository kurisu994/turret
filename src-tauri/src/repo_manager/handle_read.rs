use super::*;
impl RepoHandle {
    /// 在发起只读扫描前分配单调递增读取序号并捕获发布代际票据（用于 `try_commit_read_scan` 拦截迟到旧读）
    pub fn begin_read_ticket(&self) -> ReadTicket {
        let (ticket, state_ver, index_ver, epoch) = {
            let mut guard = lock_mutex(&self.state);
            guard.next_read_seq = guard.next_read_seq.saturating_add(1);
            let ticket = ReadTicket {
                read_seq: guard.next_read_seq,
                captured_epoch: guard.publish_epoch,
                captured_state_version: guard.state_version,
                captured_index_version: guard.index_version,
                started_during_write: guard.active_write_epoch.is_some(),
            };
            (
                ticket,
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
            )
        };
        self.coordinator
            .sync_watermarks(state_ver, index_ver, epoch, ticket.read_seq, None);
        ticket
    }
}
impl RepoHandle {
    /// 尝试提交一次只读扫描结果：
    /// - 首先强校验扫描结果的规范仓库身份与当前句柄完全一致，遇身份漂移立即返回 `Err(StaleState)` 且绝不覆写 `repo_id`；
    /// - 若读期间存在并发写操作、已有更新快照推进了代际或已有更大 `read_seq` 完成提交，自动拒收迟到旧读并返回当前最新快照；
    /// - 若检测到外部进程修改了工作区（含同文件连续编辑）、HEAD 或 `.git/index` 内容，单调递增版本号并在释放状态锁后有序广播；
    /// - 若无实质变化，仅推进 `latest_completed_read_seq` 以拦阻早发迟到读，保持原版本号不虚增。
    pub fn try_commit_read_scan(
        &self,
        ticket: ReadTicket,
        mut scan: RepoScanResult,
    ) -> Result<ReadCommitOutcome, AppError> {
        self.verify_scan_identity(&scan, None)?;
        // P1-02：发布只读快照前同步复核工作区实时规范身份，阻断直接调用 try_commit_read_scan 时的漂移提交
        verify_live_worktree_identity_sync(
            &self.canonical_paths(),
            &self.repo_id,
            None,
            Some(self.current_versions()),
        )?;

        let commit_plan = {
            let mut guard = lock_mutex(&self.state);

            if ticket.started_during_write
                || guard.active_write_epoch.is_some()
                || ticket.captured_epoch != guard.publish_epoch
                || ticket.read_seq <= guard.latest_completed_read_seq
            {
                return Ok(ReadCommitOutcome {
                    applied: false,
                    rejected_as_stale: true,
                    snapshot: guard.latest_snapshot.clone(),
                });
            }

            // 即使本次扫描无内容变化，也推进已完成读取序号，阻断更早发起但迟到返回的扫描覆盖
            guard.latest_completed_read_seq = ticket.read_seq;

            let index_changed = !scan
                .index_fingerprint
                .content_equals(&guard.latest_index_fingerprint);
            let worktree_changed = scan.worktree_fingerprint != guard.latest_worktree_fingerprint;
            let content_changed = !snapshot_content_equals(&scan.snapshot, &guard.latest_snapshot);

            if !index_changed && !worktree_changed && !content_changed {
                return Ok(ReadCommitOutcome {
                    applied: false,
                    rejected_as_stale: false,
                    snapshot: guard.latest_snapshot.clone(),
                });
            }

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
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.latest_snapshot = scan.snapshot.clone();
            guard.latest_index_fingerprint = scan.index_fingerprint.clone();
            guard.latest_fixed_index_snapshot = scan.fixed_index_snapshot;
            guard.latest_worktree_fingerprint = scan.worktree_fingerprint;
            guard.latest_published_worktree_targets = Arc::clone(&published_targets);
            guard.latest_prepared_worktree_targets.clear();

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
            commit_plan;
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

        Ok(ReadCommitOutcome {
            applied: true,
            rejected_as_stale: false,
            snapshot,
        })
    }
}
impl RepoHandle {
    /// 执行实时纯只读刷新（绝不获取写锁）：写前校验仓库身份，感知外部工作区/HEAD/Index 写入并按序号与代际守卫安全推进版本
    pub async fn refresh_snapshot(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Snapshot refresh cancelled before execution",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        self.verify_live_worktree_identity_async(None).await?;
        let ticket = self.begin_read_ticket();
        let expected_identity = self.frozen_identity();
        let extra_envs = self.git_env_overrides();
        let scan = scan_repo_snapshot_with_expected_identity_and_envs(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &self.env_state,
            &extra_envs,
            cancel,
        )
        .await?;
        self.verify_live_worktree_identity_async(None).await?;
        let outcome = self.try_commit_read_scan(ticket, scan)?;
        Ok(outcome.snapshot)
    }
}
impl RepoHandle {
    /// 实时只读读取固定 Index 快照（绝不获取写锁，供 AI 上下文等只读消费端使用）
    pub async fn read_fixed_index_snapshot(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<FixedIndexSnapshot, AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Fixed index snapshot read cancelled before execution",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        self.verify_live_worktree_identity_async(None).await?;
        let ticket = self.begin_read_ticket();
        let expected_identity = self.frozen_identity();
        let extra_envs = self.git_env_overrides();
        let scan = scan_repo_snapshot_with_expected_identity_and_envs(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &self.env_state,
            &extra_envs,
            cancel,
        )
        .await?;
        self.verify_live_worktree_identity_async(None).await?;
        let _outcome = self.try_commit_read_scan(ticket, scan)?;
        Ok(self.latest_fixed_index_snapshot())
    }
}
impl RepoHandle {
    /// 在不占用写锁的前提下执行纯只读异步任务（供 AI 上下文构造、语法高亮与只读 Diff 使用）
    pub async fn run_readonly_task<T, F, Fut>(
        &self,
        cancel: Option<&CancellationToken>,
        task: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(ReadonlyContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Readonly repository task cancelled before execution",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        self.verify_live_worktree_identity_async(None).await?;

        let (snapshot, fixed_index_snapshot) = {
            let guard = lock_mutex(&self.state);
            (
                guard.latest_snapshot.clone(),
                guard.latest_fixed_index_snapshot.clone(),
            )
        };

        let ctx = ReadonlyContext {
            repo_id: self.repo_id.clone(),
            worktree_root: self.canonical_worktree_root.clone(),
            git_dir: self.canonical_git_dir.clone(),
            common_dir: self.canonical_common_dir.clone(),
            is_linked_worktree: self.is_linked_worktree,
            env_state: self.env_state.clone(),
            snapshot,
            fixed_index_snapshot,
            cancel: cancel.cloned(),
        };

        task(ctx).await
    }
}
