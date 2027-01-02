use super::*;

/// 与当前已发布快照版本绑定的工作区目标指纹表与按需确认基线表快照
pub(crate) type DiscardWorktreeTargetsSnapshot = (
    u64,
    u64,
    Arc<HashMap<String, crate::git::reader::WorktreeTargetFingerprint>>,
    HashMap<String, PreparedWorktreeBaseline>,
);

/// 仅测试用：轻量一次性同步回调槽（`take()` 立即释锁后同步执行，零生产开销，不干扰被测互斥锁序，W3A-R3-P1-11）
#[cfg(test)]
struct TestOnceHookSlot(StdMutex<Option<Box<dyn FnOnce() + Send + 'static>>>);

#[cfg(test)]
impl std::fmt::Debug for TestOnceHookSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let armed = lock_mutex(&self.0).is_some();
        f.debug_struct("TestOnceHookSlot")
            .field("armed", &armed)
            .finish()
    }
}

#[cfg(test)]
impl TestOnceHookSlot {
    fn new() -> Self {
        Self(StdMutex::new(None))
    }

    fn set(&self, hook: Box<dyn FnOnce() + Send + 'static>) {
        *lock_mutex(&self.0) = Some(hook);
    }

    fn take_and_run(&self) {
        let hook = lock_mutex(&self.0).take();
        if let Some(callback) = hook {
            callback();
        }
    }
}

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
    /// 若句柄由显式隔离 `RepoManager::with_env_and_data_dir` 打开或经 `mount_isolated_runtime_to_services` 挂载，
    /// 与所属 `RepoManager` 共享单次冻结的隔离废纸篓策略（含冻结失败错误，P0-07 / P1-N01 / P0-R7-06）
    isolated_trash_policy: Arc<StdMutex<IsolatedTrashPolicy>>,
    pub(super) coordinator: Arc<RepoCoordinatorEntry>,
    /// 当前活动打开会话令牌（关仓时先将旧令牌标记 `closed = true`，持写重开复用句柄时签发新代次令牌）。
    /// 全局同步锁序严格固定为：`window_bindings -> registry -> coordinator.watermarks -> session -> state`
    /// （`broadcast_lock` 仅在释放 `state` 后单独获取）；严禁在持有 `state` 锁时获取 `session` 锁（P1-R9-01）。
    session: StdMutex<Arc<RepoSessionToken>>,
    pub(super) state: StdMutex<RepoRuntimeState>,
    /// 独立广播串行锁（记录已广播的最高 `state_version`）：
    /// 仅在释放 `state` 锁之后获取，按单调顺序调用 `watch::Sender::send_replace()`，彻底消除锁反转与乱序广播。
    broadcast_lock: StdMutex<u64>,
    snapshot_tx: watch::Sender<RepoSnapshot>,
    version_listeners: Arc<VersionListenerHub>,
    /// 当前仓库句柄所属管理器的进程内存撤销栈（按规范化 `canonical_git_dir` 分仓隔离）
    undo_stack: Arc<crate::undo_stack::UndoStackStore>,
    /// 仅测试用：`mark_session_closed` 已持 `session` 锁、即将调用 `token.mark_closed()` 争抢 `launch_gate` 之前触发（W3A-R3-P1-11）
    #[cfg(test)]
    before_close_launch_gate_hook: TestOnceHookSlot,
    /// 仅测试用：`try_acquire_current_session_launch_permit` 通过 `token.is_closed()` 快速预检、即将获取 `session` 锁之前触发（W3A-R3-P1-11）
    #[cfg(test)]
    before_acquire_session_lock_hook: TestOnceHookSlot,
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
/// 构造 `RepoHandle` 时共享的运行时环境与协作组件依赖集合
pub(super) struct RepoHandleRuntimeDeps {
    pub(super) env_state: EnvFixState,
    pub(super) git_env_overrides: Arc<StdMutex<Vec<(OsString, OsString)>>>,
    pub(super) isolated_trash_policy: Arc<StdMutex<IsolatedTrashPolicy>>,
    pub(super) version_listeners: Arc<VersionListenerHub>,
    pub(super) undo_stack: Arc<crate::undo_stack::UndoStackStore>,
}

impl RepoHandle {
    /// 基于持久协调条目复用仍存活的同身份句柄，或按单调递增水位构造新句柄（绝不将版本号回退到 1）
    pub(super) fn create_or_reuse_with_coordinator(
        canonical: CanonicalRepoPaths,
        mut scan: RepoScanResult,
        coordinator: Arc<RepoCoordinatorEntry>,
        deps: RepoHandleRuntimeDeps,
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

        let published_targets = Arc::new(scan.published_worktree_targets);
        crate::git::reader::record_published_scan_worktree_targets(
            &scan.snapshot,
            &scan.index_fingerprint,
            &canonical.worktree_root,
            &canonical.git_dir,
            (*published_targets).clone(),
        );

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
            latest_published_worktree_targets: published_targets,
            latest_prepared_worktree_targets: PreparedWorktreeTargetTable::default(),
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
            env_state: deps.env_state,
            git_env_overrides: deps.git_env_overrides,
            isolated_trash_policy: deps.isolated_trash_policy,
            coordinator: Arc::clone(&coordinator),
            session: StdMutex::new(session_token),
            state: StdMutex::new(runtime_state),
            broadcast_lock: StdMutex::new(init_state_version),
            snapshot_tx,
            version_listeners: deps.version_listeners,
            undo_stack: deps.undo_stack,
            #[cfg(test)]
            before_close_launch_gate_hook: TestOnceHookSlot::new(),
            #[cfg(test)]
            before_acquire_session_lock_hook: TestOnceHookSlot::new(),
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

    /// 获取当前句柄绑定的进程内存撤销栈引用
    pub fn undo_stack(&self) -> &Arc<crate::undo_stack::UndoStackStore> {
        &self.undo_stack
    }

    /// 返回当前句柄冻结的仓库物理目录节点身份（worktree / git_dir / common_dir，用于同路径换仓隔离）
    pub fn physical_identity(&self) -> RepoPhysicalIdentity {
        RepoPhysicalIdentity {
            worktree_identity: self.worktree_identity,
            git_dir_identity: self.git_dir_identity,
            common_dir_identity: self.common_dir_identity,
        }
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
    /// 获取当前句柄 `session` 锁（仅供模块内遵守全局 `session -> state` 统一锁序的临界区使用，P1-R9-01）
    pub(super) fn lock_session(&self) -> MutexGuard<'_, Arc<RepoSessionToken>> {
        lock_mutex(&self.session)
    }

    /// 校验给定令牌是否仍为当前句柄的有效活动会话（同一 `repo_id`、同一 `session_generation` 且未关闭）
    /// 注意：本方法内部会获取 `session` 锁，严禁在持有 `state` 或 `launch_gate` 锁时调用（须遵循全局 `session -> {launch_gate, state}` 锁序，W3A-R2-P1-13）。
    pub fn is_session_token_current(&self, token: &RepoSessionToken) -> bool {
        if token.is_closed() || token.repo_id() != self.repo_id {
            return false;
        }
        let current = lock_mutex(&self.session);
        current.is_active() && current.session_generation() == token.session_generation()
    }

    /// 按全局统一锁序 `session -> launch_gate` 原子核验给定会话令牌仍为当前活跃会话并获取短期写进程启动许可（W3A-R2-P1-13）：
    /// - 先锁 `session` 核对代次与活跃态，在仍持 `session` 锁时调用 `token.try_acquire_launch_permit()`，随后释放 `session` 锁返回许可；
    /// - 与 `mark_session_closed()` / `reopen_session()` 的 `session -> launch_gate -> state` 锁序严格同向，彻底根除反向取锁死锁；
    /// - 持有返回的 `SessionLaunchPermit` 期间，严禁再获取 `session` 或 `state` 锁。
    pub fn try_acquire_current_session_launch_permit<'a>(
        &self,
        token: &'a RepoSessionToken,
    ) -> Option<SessionLaunchPermit<'a>> {
        if token.is_closed() || token.repo_id() != self.repo_id {
            return None;
        }
        #[cfg(test)]
        self.before_acquire_session_lock_hook.take_and_run();
        let current = lock_mutex(&self.session);
        if !current.is_active() || current.session_generation() != token.session_generation() {
            return None;
        }
        let permit = token.try_acquire_launch_permit()?;
        drop(current);
        Some(permit)
    }

    /// 仅测试用：安装一次性钩子，在 `mark_session_closed` 已持有 `session` 锁、即将调用 `token.mark_closed()` 争抢 `launch_gate` 之前触发（W3A-R3-P1-11）
    #[cfg(test)]
    pub(crate) fn set_before_close_launch_gate_hook_for_test<F>(&self, hook: F)
    where
        F: FnOnce() + Send + 'static,
    {
        self.before_close_launch_gate_hook.set(Box::new(hook));
    }

    /// 仅测试用：安装一次性钩子，在 `try_acquire_current_session_launch_permit` 通过 `token.is_closed()` 快速预检、即将获取 `session` 锁之前触发（W3A-R3-P1-11）
    #[cfg(test)]
    pub(crate) fn set_before_acquire_session_lock_hook_for_test<F>(&self, hook: F)
    where
        F: FnOnce() + Send + 'static,
    {
        self.before_acquire_session_lock_hook.set(Box::new(hook));
    }

    /// 仅测试用：持有当前句柄 `session` 锁期间执行回调，用于构造确定性双向屏障验证无锁序反转死锁（W3A-R2-P1-13）
    #[cfg(test)]
    pub(crate) fn with_session_lock_held_for_test<F: FnOnce()>(&self, f: F) {
        let _guard = lock_mutex(&self.session);
        f();
    }
}
impl RepoHandle {
    /// 原子标记当前会话为已关闭、立即作废本句柄全部 Discard 准备记录并返回被关闭的会话令牌（P1-07 / P1-R8-03，锁序严格为 `session -> state`）
    pub(super) fn mark_session_closed(&self) -> Arc<RepoSessionToken> {
        let session_guard = lock_mutex(&self.session);
        let token = Arc::clone(&session_guard);
        #[cfg(test)]
        self.before_close_launch_gate_hook.take_and_run();
        token.mark_closed();
        lock_mutex(&self.state)
            .latest_prepared_worktree_targets
            .clear();
        token
    }
}
impl RepoHandle {
    /// 持写期间重开复用句柄时签发严格递增代次的新会话令牌，并立即清空旧会话遗留的全部 Discard 准备记录（P1-R8-03，锁序严格为 `session -> state`）
    pub(super) fn reopen_session(&self) -> Arc<RepoSessionToken> {
        let mut session_guard = lock_mutex(&self.session);
        session_guard.mark_closed();
        let next = RepoSessionToken::new(self.repo_id.clone());
        *session_guard = Arc::clone(&next);
        lock_mutex(&self.state)
            .latest_prepared_worktree_targets
            .clear();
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
    /// 获取与当前已发布快照严格同版本绑定的不可变工作区目标指纹表及版本号（P0-04）
    pub(crate) fn latest_published_worktree_targets(
        &self,
    ) -> (
        u64,
        u64,
        Arc<HashMap<String, crate::git::reader::WorktreeTargetFingerprint>>,
    ) {
        let guard = lock_mutex(&self.state);
        (
            guard.state_version,
            guard.index_version,
            Arc::clone(&guard.latest_published_worktree_targets),
        )
    }

    /// 获取与当前已发布快照同版本绑定的已发布工作区目标指纹表及按需准备确认基线表（含准备代次凭据，P0-04 / P2-R3-02 / P1-R5-03）
    pub(crate) fn latest_discard_worktree_targets(&self) -> DiscardWorktreeTargetsSnapshot {
        let guard = lock_mutex(&self.state);
        (
            guard.state_version,
            guard.index_version,
            Arc::clone(&guard.latest_published_worktree_targets),
            guard.latest_prepared_worktree_targets.snapshot_map(),
        )
    }

    /// 获取当前已发布快照对应的 Index 内容指纹（只读核验用途，不占写锁）
    pub(crate) fn latest_index_fingerprint(&self) -> IndexFingerprint {
        let guard = lock_mutex(&self.state);
        guard.latest_index_fingerprint.clone()
    }

    /// 在不推进版本号且不覆盖已发布基线的前提下，为当前已发布版本登记按需计算的确认基线并签发唯一不可复用准备代次凭据（P2-R3-02 / P1-R5-03 / P2-R5-03）：
    /// - 版本已变化或存在在途写操作时返回 `StaleState`；
    /// - 若路径在已发布表或当前仍在表中的按需记录中已存在且指纹不同，拒绝覆盖并返回 `StaleState`（防绕过盘面变更检测）；
    /// - 同一路径淘汰后或同版本重新预览时均签发全新 `preparation_token`，旧凭据彻底永久失效，无法复用新登记基线；
    /// - 达到容量上限时以 O(k log N) 批量 LRU 淘汰最旧预览记录。
    pub(crate) fn register_prepared_worktree_targets(
        &self,
        session_generation: u64,
        expected_state_version: u64,
        expected_index_version: u64,
        entries: HashMap<String, crate::git::reader::WorktreeTargetFingerprint>,
    ) -> Result<String, AppError> {
        // P1-R8-03：按统一锁序 `session -> state` 原子核验当前会话活跃且代次精确匹配，防止并发关仓/重开期间写入旧会话准备凭据
        let session_guard = lock_mutex(&self.session);
        if !session_guard.is_active() || session_guard.session_generation() != session_generation {
            drop(session_guard);
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::stale_state(
                format!(
                    "仓库会话 '{}'（代次 {session_generation}）已关闭或已被新会话替代，已拒绝登记 Discard 准备凭据",
                    self.repo_id
                ),
                None,
                Some(cur_state),
                Some(cur_index),
            ));
        }

        let mut guard = lock_mutex(&self.state);
        if guard.active_write_epoch.is_some()
            || guard.state_version != expected_state_version
            || guard.index_version != expected_index_version
        {
            return Err(AppError::stale_state(
                "仓库状态在准备丢弃确认数据期间发生变化，请刷新后重试",
                None,
                Some(guard.state_version),
                Some(guard.index_version),
            ));
        }

        for (path, fp) in &entries {
            if let Some(published) = guard.latest_published_worktree_targets.get(path) {
                if published != fp {
                    return Err(AppError::stale_state(
                        format!(
                            "目标路径 '{path}' 已与当前已发布快照不一致，请刷新仓库状态后重新确认"
                        ),
                        None,
                        Some(guard.state_version),
                        Some(guard.index_version),
                    ));
                }
            }
            if let Some(existing) = guard.latest_prepared_worktree_targets.get(path) {
                if existing.session_generation == session_generation && &existing.fingerprint != fp {
                    return Err(AppError::stale_state(
                        format!(
                            "目标路径 '{path}' 自上次确认准备后已发生变化，请刷新仓库状态后重新确认"
                        ),
                        None,
                        Some(guard.state_version),
                        Some(guard.index_version),
                    ));
                }
            }
        }

        let prep_gen = NEXT_PREPARED_DISCARD_GENERATION.fetch_add(1, Ordering::Relaxed);
        let nonce = uuid::Uuid::new_v4().simple();
        let preparation_token = format!("prep-{nonce}-{session_generation}-{prep_gen}");
        let published_ref = Arc::clone(&guard.latest_published_worktree_targets);
        guard.latest_prepared_worktree_targets.insert_with_lru(
            &published_ref,
            entries,
            session_generation,
            &preparation_token,
        )?;
        Ok(preparation_token)
    }

    /// 仅测试用：覆写单版本按需准备确认基线表容量上限，用于确定性验证 LRU 淘汰与被淘汰旧确认拒写（P1-R4-03）
    #[cfg(test)]
    pub(crate) fn set_prepared_worktree_target_cap_for_test(&self, cap: Option<usize>) {
        let mut guard = lock_mutex(&self.state);
        guard
            .latest_prepared_worktree_targets
            .set_max_entries_override(cap);
    }

    /// 返回当前句柄共享的显式隔离废纸篓策略快照（P0-07 / P1-N01 / P0-R7-06）
    pub(crate) fn isolated_trash_policy(&self) -> IsolatedTrashPolicy {
        lock_mutex(&self.isolated_trash_policy).clone()
    }

    /// 仅测试用：从已发布工作区目标指纹表移除指定路径，模拟大仓超过 16,384 扫描缓存上限或基线缺失（P2-R3-02 / P0-04）
    #[cfg(test)]
    pub(crate) fn remove_published_worktree_target_for_test(&self, path: &str) {
        let mut guard = lock_mutex(&self.state);
        let mut cloned = (*guard.latest_published_worktree_targets).clone();
        cloned.remove(path);
        guard.latest_published_worktree_targets = Arc::new(cloned);
    }

    /// 仅测试用：清空当前版本的已发布与按需工作区目标指纹表，模拟大仓扫描上限外或基线缺失场景（P2-R3-02 / P0-04）
    #[cfg(test)]
    pub(crate) fn clear_published_worktree_targets_for_test(&self) {
        let mut guard = lock_mutex(&self.state);
        guard.latest_published_worktree_targets = Arc::new(HashMap::new());
        guard.latest_prepared_worktree_targets.clear();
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
