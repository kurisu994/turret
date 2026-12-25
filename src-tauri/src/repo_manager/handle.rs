use super::*;

/// 单个物理仓库（按规范 `canonical_git_dir` 唯一标识）的并发协调句柄
#[derive(Debug)]
pub struct RepoHandle {
    pub(super) repo_id: String,
    pub(super) canonical_worktree_root: PathBuf,
    pub(super) canonical_git_dir: PathBuf,
    pub(super) canonical_common_dir: PathBuf,
    worktree_identity: crate::platform::FileIdentity,
    git_dir_identity: crate::platform::FileIdentity,
    common_dir_identity: crate::platform::FileIdentity,
    pub(super) is_linked_worktree: bool,
    pub(super) env_state: EnvFixState,
    /// 可选受控 Git 子进程环境变量覆盖（生产默认为空；供隔离测试贯通 HOME / GIT_CONFIG_GLOBAL / 固定时间与身份，P1-10）
    git_env_overrides: Arc<StdMutex<Vec<(OsString, OsString)>>>,
    pub(super) coordinator: Arc<RepoCoordinatorEntry>,
    /// 当前活动打开会话令牌（关仓时先将旧令牌标记 `closed = true`，持写重开复用句柄时签发新代次令牌）
    session: StdMutex<Arc<RepoSessionToken>>,
    pub(super) state: StdMutex<RepoRuntimeState>,
    /// 独立广播串行锁（记录已广播的最高 `state_version`）：
    /// 仅在释放 `state` 锁之后获取，按单调顺序调用 `watch::Sender::send_replace()`，彻底消除锁反转与乱序广播。
    broadcast_lock: StdMutex<u64>,
    snapshot_tx: watch::Sender<RepoSnapshot>,
    version_listeners: Arc<VersionListenerHub>,
}

impl Drop for RepoHandle {
    fn drop(&mut self) {
        let (state_ver, index_ver, epoch, read_seq, fp) = {
            let guard = lock_mutex(&self.state);
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
                guard.latest_index_fingerprint.clone(),
            )
        };
        self.coordinator
            .sync_watermarks(state_ver, index_ver, epoch, read_seq, Some(&fp));
    }
}
impl RepoHandle {
    /// 基于持久协调条目复用仍存活的同身份句柄，或按单调递增水位构造新句柄（绝不将版本号回退到 1）
    pub(super) fn create_or_reuse_with_coordinator(
        canonical: CanonicalRepoPaths,
        mut scan: RepoScanResult,
        env_state: EnvFixState,
        git_env_overrides: Arc<StdMutex<Vec<(OsString, OsString)>>>,
        coordinator: Arc<RepoCoordinatorEntry>,
        version_listeners: Arc<VersionListenerHub>,
    ) -> (Arc<Self>, bool) {
        let repo_id = derive_repo_id(&canonical.git_dir);
        let mut wm = lock_mutex(&coordinator.watermarks);

        if let Some(existing) = wm.live_handle.upgrade() {
            if existing.matches_canonical(&canonical)
                && (existing.is_session_active() || coordinator.has_active_writes())
            {
                if existing.is_closed() {
                    let _ = existing.reopen_session();
                }
                return (existing, true);
            }
        }

        let (init_state_version, init_index_version, init_publish_epoch, init_read_seq) =
            if wm.state_version == 0 {
                (1u64, 1u64, 1u64, 0u64)
            } else {
                let next_state = wm.state_version.saturating_add(1);
                let index_changed = wm
                    .latest_index_fingerprint
                    .as_ref()
                    .is_none_or(|prev| !scan.index_fingerprint.content_equals(prev));
                let next_index = if index_changed {
                    wm.index_version.saturating_add(1)
                } else {
                    wm.index_version.max(1)
                };
                let next_epoch = wm.publish_epoch.saturating_add(1);
                (next_state, next_index, next_epoch, wm.next_read_seq)
            };

        scan.snapshot.state_version = init_state_version;
        scan.snapshot.index_version = init_index_version;
        scan.fixed_index_snapshot.index_version = init_index_version;

        let (snapshot_tx, _rx) = watch::channel(scan.snapshot.clone());
        let runtime_state = RepoRuntimeState {
            state_version: init_state_version,
            index_version: init_index_version,
            publish_epoch: init_publish_epoch,
            next_read_seq: init_read_seq,
            latest_completed_read_seq: init_read_seq,
            active_write_epoch: None,
            recovery: RecoveryState::default(),
            latest_snapshot: scan.snapshot,
            latest_index_fingerprint: scan.index_fingerprint.clone(),
            latest_fixed_index_snapshot: scan.fixed_index_snapshot,
            latest_worktree_fingerprint: scan.worktree_fingerprint,
        };

        wm.state_version = init_state_version;
        wm.index_version = init_index_version;
        wm.publish_epoch = init_publish_epoch;
        wm.next_read_seq = init_read_seq;
        wm.latest_index_fingerprint = Some(scan.index_fingerprint);

        let session_token = RepoSessionToken::new(repo_id.clone());
        let handle = Arc::new(Self {
            repo_id,
            canonical_worktree_root: canonical.worktree_root,
            canonical_git_dir: canonical.git_dir,
            canonical_common_dir: canonical.common_dir,
            worktree_identity: canonical.worktree_identity,
            git_dir_identity: canonical.git_dir_identity,
            common_dir_identity: canonical.common_dir_identity,
            is_linked_worktree: canonical.is_linked_worktree,
            env_state,
            git_env_overrides,
            coordinator: Arc::clone(&coordinator),
            session: StdMutex::new(session_token),
            state: StdMutex::new(runtime_state),
            broadcast_lock: StdMutex::new(init_state_version),
            snapshot_tx,
            version_listeners,
        });
        wm.live_handle = Arc::downgrade(&handle);
        (handle, false)
    }
}
impl RepoHandle {
    /// 返回仓库稳定唯一标识 `repo_id`
    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }
}
impl RepoHandle {
    /// 返回当前活动打开会话的全局单调递增代次（>= 1）
    pub fn session_generation(&self) -> u64 {
        lock_mutex(&self.session).session_generation()
    }
}
impl RepoHandle {
    /// 查询当前句柄关联的打开会话是否已关闭
    pub fn is_closed(&self) -> bool {
        lock_mutex(&self.session).is_closed()
    }
}
impl RepoHandle {
    /// 查询当前句柄关联的打开会话是否处于有效未关闭状态
    pub fn is_session_active(&self) -> bool {
        !self.is_closed()
    }
}
impl RepoHandle {
    /// 捕获当前打开会话的不可变令牌（含 `repo_id`、`session_generation` 与 `Arc<AtomicBool>` 关闭标记），
    /// 供图片预览签发/解析与 watcher 绑定同一有效会话
    pub fn session_token(&self) -> Arc<RepoSessionToken> {
        Arc::clone(&lock_mutex(&self.session))
    }
}
impl RepoHandle {
    /// 校验给定令牌是否仍为当前句柄的有效活动会话（同一 `repo_id`、同一 `session_generation` 且未关闭）
    pub fn is_session_token_current(&self, token: &RepoSessionToken) -> bool {
        if token.is_closed() || token.repo_id() != self.repo_id {
            return false;
        }
        let current = lock_mutex(&self.session);
        current.is_active() && current.session_generation() == token.session_generation()
    }
}
impl RepoHandle {
    /// 原子标记当前会话为已关闭并返回被关闭的会话令牌（P1-07：关仓时先使会话失效再摘除句柄）
    pub(super) fn mark_session_closed(&self) -> Arc<RepoSessionToken> {
        let token = Arc::clone(&lock_mutex(&self.session));
        token.mark_closed();
        token
    }
}
impl RepoHandle {
    /// 持写期间重开复用句柄时签发严格递增代次的新会话令牌（旧令牌保持永久关闭失效）
    pub(super) fn reopen_session(&self) -> Arc<RepoSessionToken> {
        let mut guard = lock_mutex(&self.session);
        guard.mark_closed();
        let next = RepoSessionToken::new(self.repo_id.clone());
        *guard = Arc::clone(&next);
        next
    }
}
impl RepoHandle {
    /// 返回规范化后的工作区根目录路径
    pub fn worktree_root(&self) -> &Path {
        &self.canonical_worktree_root
    }
}
impl RepoHandle {
    /// 返回规范化后的 `.git` 目录路径
    pub fn git_dir(&self) -> &Path {
        &self.canonical_git_dir
    }
}
impl RepoHandle {
    /// 返回规范化后的共享公共目录路径
    pub fn common_dir(&self) -> &Path {
        &self.canonical_common_dir
    }
}
impl RepoHandle {
    /// 返回当前仓库是否为 linked worktree
    pub fn is_linked_worktree(&self) -> bool {
        self.is_linked_worktree
    }
}
impl RepoHandle {
    /// 返回当前仓库句柄绑定的 `EnvFixState` 只读引用（供同写锁区间内复用同源环境状态执行只读刷新）
    pub fn env_state(&self) -> &EnvFixState {
        &self.env_state
    }
}
impl RepoHandle {
    /// 返回当前仓库句柄生效的受控 Git 子进程环境变量覆盖副本（生产默认为空列表，P1-10）
    pub fn git_env_overrides(&self) -> Vec<(OsString, OsString)> {
        lock_mutex(&self.git_env_overrides).clone()
    }
}
impl RepoHandle {
    /// 配置当前仓库句柄（及同源管理器）的受控 Git 子进程环境变量覆盖（供隔离测试贯通子进程环境，P1-10）
    pub fn set_git_env_overrides(&self, envs: Vec<(OsString, OsString)>) {
        let mut guard = lock_mutex(&self.git_env_overrides);
        *guard = envs;
    }
}
impl RepoHandle {
    /// 返回当前已发布的 `(state_version, index_version)` 版本号对（不占写锁）
    pub fn current_versions(&self) -> (u64, u64) {
        let guard = lock_mutex(&self.state);
        (guard.state_version, guard.index_version)
    }
}
impl RepoHandle {
    /// 查询当前仓库缓存是否因写任务异常退出或重扫失败而处于需要恢复状态（不占写锁）
    pub fn needs_recovery(&self) -> bool {
        let guard = lock_mutex(&self.state);
        guard.recovery.needs_recovery
    }
}
impl RepoHandle {
    /// 获取当前恢复状态诊断快照（不占写锁）
    pub fn recovery_state(&self) -> RecoveryState {
        let guard = lock_mutex(&self.state);
        guard.recovery.clone()
    }
}
impl RepoHandle {
    /// 获取当前最新缓存的权威状态快照（零 IO、绝不占写锁）
    pub fn latest_snapshot(&self) -> RepoSnapshot {
        let guard = lock_mutex(&self.state);
        guard.latest_snapshot.clone()
    }
}
impl RepoHandle {
    /// 获取当前最新缓存的固定 Index 快照（零 IO、绝不占写锁）
    pub fn latest_fixed_index_snapshot(&self) -> FixedIndexSnapshot {
        let guard = lock_mutex(&self.state);
        guard.latest_fixed_index_snapshot.clone()
    }
}
impl RepoHandle {
    /// 订阅该仓库的单调版本快照广播通道（绝不占写锁）
    pub fn subscribe(&self) -> watch::Receiver<RepoSnapshot> {
        self.snapshot_tx.subscribe()
    }
}
impl RepoHandle {
    pub(super) fn canonical_paths(&self) -> CanonicalRepoPaths {
        CanonicalRepoPaths {
            worktree_root: self.canonical_worktree_root.clone(),
            git_dir: self.canonical_git_dir.clone(),
            common_dir: self.canonical_common_dir.clone(),
            worktree_identity: self.worktree_identity,
            git_dir_identity: self.git_dir_identity,
            common_dir_identity: self.common_dir_identity,
            is_linked_worktree: self.is_linked_worktree,
        }
    }
}
impl RepoHandle {
    pub(super) fn frozen_identity(&self) -> FrozenRepoIdentity {
        FrozenRepoIdentity {
            worktree_root: self.canonical_worktree_root.clone(),
            git_dir: self.canonical_git_dir.clone(),
            common_dir: self.canonical_common_dir.clone(),
            is_linked_worktree: self.is_linked_worktree,
        }
    }
}
impl RepoHandle {
    pub(super) fn is_write_active(&self) -> bool {
        let guard = lock_mutex(&self.state);
        guard.active_write_epoch.is_some()
    }
}
impl RepoHandle {
    pub(super) fn sync_watermarks_to_coordinator(&self) {
        let (state_ver, index_ver, epoch, read_seq, fp) = {
            let guard = lock_mutex(&self.state);
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
                guard.latest_index_fingerprint.clone(),
            )
        };
        self.coordinator
            .sync_watermarks(state_ver, index_ver, epoch, read_seq, Some(&fp));
    }
}
impl RepoHandle {
    pub(super) fn matches_canonical(&self, canonical: &CanonicalRepoPaths) -> bool {
        self.canonical_worktree_root == canonical.worktree_root
            && self.canonical_git_dir == canonical.git_dir
            && self.canonical_common_dir == canonical.common_dir
            && self.worktree_identity == canonical.worktree_identity
            && self.git_dir_identity == canonical.git_dir_identity
            && self.common_dir_identity == canonical.common_dir_identity
            && self.is_linked_worktree == canonical.is_linked_worktree
            && derive_repo_id(&canonical.git_dir) == self.repo_id
    }
}
impl RepoHandle {
    pub(super) fn verify_matches_canonical(
        &self,
        canonical: &CanonicalRepoPaths,
        operation_id: Option<String>,
    ) -> Result<(), AppError> {
        if self.matches_canonical(canonical) {
            return Ok(());
        }
        let (cur_state, cur_index) = self.current_versions();
        Err(AppError::stale_state(
            format!(
                "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                self.repo_id,
                self.canonical_worktree_root.display(),
                self.canonical_git_dir.display(),
                self.canonical_common_dir.display(),
                self.is_linked_worktree,
                canonical.worktree_root.display(),
                canonical.git_dir.display(),
                canonical.common_dir.display(),
                canonical.is_linked_worktree,
            ),
            operation_id,
            Some(cur_state),
            Some(cur_index),
        ))
    }
}
impl RepoHandle {
    pub(super) fn verify_scan_identity(
        &self,
        scan: &RepoScanResult,
        operation_id: Option<String>,
    ) -> Result<(), AppError> {
        let actual_repo_id = derive_repo_id(&scan.canonical_git_dir);
        let (fixed_wt, fixed_git, fixed_common, fixed_linked) =
            scan.fixed_index_snapshot.frozen_canonical_identity();
        let matches = scan.canonical_worktree_root == self.canonical_worktree_root
            && scan.canonical_git_dir == self.canonical_git_dir
            && scan.canonical_common_dir == self.canonical_common_dir
            && scan.is_linked_worktree == self.is_linked_worktree
            && fixed_wt == self.canonical_worktree_root.as_path()
            && fixed_git == self.canonical_git_dir.as_path()
            && fixed_common == self.canonical_common_dir.as_path()
            && fixed_linked == self.is_linked_worktree
            && actual_repo_id == self.repo_id
            && scan.snapshot.repo_id == self.repo_id
            && scan.fixed_index_snapshot.repo_id == self.repo_id;

        if matches {
            return Ok(());
        }

        let (cur_state, cur_index) = self.current_versions();
        Err(AppError::stale_state(
            format!(
                "Repository scan identity mismatch for handle '{}': scan repo_id='{}', derived='{}', git_dir='{}' (expected '{}')",
                self.repo_id,
                scan.snapshot.repo_id,
                actual_repo_id,
                scan.canonical_git_dir.display(),
                self.canonical_git_dir.display(),
            ),
            operation_id,
            Some(cur_state),
            Some(cur_index),
        ))
    }
}
impl RepoHandle {
    /// 同步核验当前仓库句柄绑定的工作区、git_dir、common_dir 实时路径与物理文件身份（FileIdentity）未漂移
    pub fn verify_live_worktree_identity_sync(
        &self,
        operation_id: Option<String>,
    ) -> Result<(), AppError> {
        verify_live_worktree_identity_sync(
            &self.canonical_paths(),
            &self.repo_id,
            operation_id,
            Some(self.current_versions()),
        )
    }

    /// 异步核验当前仓库句柄绑定的工作区、git_dir、common_dir 实时路径与物理文件身份（FileIdentity）未漂移
    pub async fn verify_live_worktree_identity_async(
        &self,
        operation_id: Option<String>,
    ) -> Result<(), AppError> {
        verify_live_canonical_identity_async(
            self.canonical_paths(),
            self.repo_id.clone(),
            operation_id,
            Some(self.current_versions()),
        )
        .await
    }
}
impl RepoHandle {
    /// 释放 `state` 锁之后按单调版本号有序广播新快照并通知全局监听器（杜绝锁反转与旧广播覆盖新广播）
    pub(super) fn broadcast_snapshot(&self, snapshot: RepoSnapshot) {
        let event = {
            let mut last_broadcast = lock_mutex(&self.broadcast_lock);
            if snapshot.state_version <= *last_broadcast {
                return;
            }
            let _ = self.snapshot_tx.send_replace(snapshot.clone());
            *last_broadcast = snapshot.state_version;
            RepoSnapshotUpdatedEvent::from_snapshot(snapshot)
        };
        self.version_listeners.notify(event);
    }
}
