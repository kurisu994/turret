use super::*;

/// 正在并发打开中的仓库保留位记录（按规范 `repo_id` 唯一占位，防止同仓多窗并发互搏）
#[derive(Debug, Clone)]
pub(super) struct OpenReservation {
    pub(super) reservation_id: u64,
    pub(super) repo_id: String,
    pub(super) window_label: String,
    pub(super) canonical_worktree_path: String,
    pub(super) canonical_git_dir_path: String,
}

/// 窗口与仓库双向绑定表、并发打开保留位及 Clone 待交付核验状态（单一锁管理，统一锁序 `window_bindings -> registry`，绝不跨 `.await` 持有，I-R2-P1-01）
#[derive(Debug)]
pub(super) struct WindowBindingState {
    next_window_seq: u64,
    pub(super) next_reservation_id: u64,
    /// `window_label -> repo_id`
    pub(super) window_to_repo: HashMap<String, String>,
    /// `repo_id -> 已绑定窗口标签列表`（按绑定顺序保留，支持同仓多窗引用计数）
    pub(super) repo_to_windows: HashMap<String, Vec<String>>,
    /// 正在并发打开中的仓库保留位：`repo_id -> OpenReservation`
    pub(super) opening_by_repo: HashMap<String, OpenReservation>,
    /// 正在并发打开中已预留的窗口标签：`window_label -> repo_id`
    pub(super) reserved_windows: HashMap<String, String>,
    /// Clone 成功交付后等待首次开窗接管提交的物理仓库身份与精确会话代次表（并入同锁消除锁序反转，I-R2-P1-01 / I-R2-P1-04）
    pub(super) pending_clone_deliveries: Vec<ExpectedCloneDelivery>,
    /// 保留位提交或回滚时的状态变更通知（供新窗口启动瞬时等待对应标签完成提交）
    pub(super) commit_notify: Arc<Notify>,
    /// 无丢唤醒的窗口绑定/交付状态单调序列通道（供已认领 Clone 交付的并发开窗有序等待，RES-R1-P1-02）
    pub(super) commit_seq_tx: watch::Sender<u64>,
}

impl Default for WindowBindingState {
    fn default() -> Self {
        let (commit_seq_tx, _) = watch::channel(0u64);
        Self {
            next_window_seq: 0,
            next_reservation_id: 0,
            window_to_repo: HashMap::new(),
            repo_to_windows: HashMap::new(),
            opening_by_repo: HashMap::new(),
            reserved_windows: HashMap::new(),
            pending_clone_deliveries: Vec::new(),
            commit_notify: Arc::new(Notify::new()),
            commit_seq_tx,
        }
    }
}

impl WindowBindingState {
    /// 推进单调状态序列并返回 `commit_notify` 句柄，保证任何持锁后订阅的等待方绝不丢失唤醒（RES-R1-P1-02）
    pub(super) fn signal_state_change_locked(&self) -> Arc<Notify> {
        self.commit_seq_tx.send_modify(|seq| {
            *seq = seq.saturating_add(1);
        });
        Arc::clone(&self.commit_notify)
    }

    fn is_window_label_in_use(&self, label: &str) -> bool {
        self.window_to_repo.contains_key(label) || self.reserved_windows.contains_key(label)
    }

    /// 分配不与已绑定窗口或并发占位窗口冲突的窗口标签（优先采用空闲的 `preferred`）
    pub(super) fn allocate_window_label(&mut self, preferred: Option<&str>) -> String {
        if let Some(raw) = preferred {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !self.is_window_label_in_use(trimmed) {
                return trimmed.to_string();
            }
        }
        loop {
            self.next_window_seq = self.next_window_seq.saturating_add(1);
            let candidate = format!("{REPO_WINDOW_LABEL_PREFIX}{}", self.next_window_seq);
            if !self.is_window_label_in_use(&candidate) {
                return candidate;
            }
        }
    }

    /// 绑定窗口到目标仓库；若该窗口原绑定了另一旧仓且旧仓不再被任何窗口或并发保留位引用，返回 `Some(prev_repo_id)`
    pub(super) fn bind_locked(&mut self, window_label: &str, repo_id: &str) -> Option<String> {
        if self
            .window_to_repo
            .get(window_label)
            .is_some_and(|prev_repo| prev_repo == repo_id)
        {
            return None;
        }
        let mut unreferenced_prev = None;
        if let Some(prev_repo) = self
            .window_to_repo
            .insert(window_label.to_string(), repo_id.to_string())
        {
            let became_empty = match self.repo_to_windows.get_mut(&prev_repo) {
                Some(labels) => {
                    labels.retain(|lbl| lbl != window_label);
                    labels.is_empty()
                }
                None => true,
            };
            if became_empty {
                self.repo_to_windows.remove(&prev_repo);
                if !self.opening_by_repo.contains_key(&prev_repo) {
                    unreferenced_prev = Some(prev_repo);
                }
            }
        }
        let labels = self.repo_to_windows.entry(repo_id.to_string()).or_default();
        if !labels.iter().any(|lbl| lbl == window_label) {
            labels.push(window_label.to_string());
        }
        unreferenced_prev
    }

    /// 解除窗口绑定并返回 `(repo_id, still_referenced)`（保留位亦计入引用，防止误关正并发打开中的仓库）
    pub(super) fn unbind_locked(&mut self, window_label: &str) -> Option<(String, bool)> {
        let repo_id = self.window_to_repo.remove(window_label)?;
        let has_other_windows = if let Some(labels) = self.repo_to_windows.get_mut(&repo_id) {
            labels.retain(|lbl| lbl != window_label);
            if labels.is_empty() {
                self.repo_to_windows.remove(&repo_id);
                false
            } else {
                true
            }
        } else {
            false
        };
        let still_referenced = has_other_windows || self.opening_by_repo.contains_key(&repo_id);
        Some((repo_id, still_referenced))
    }

    pub(super) fn unbind_all_for_repo_locked(&mut self, repo_id: &str) {
        if let Some(labels) = self.repo_to_windows.remove(repo_id) {
            for label in labels {
                if self
                    .window_to_repo
                    .get(&label)
                    .is_some_and(|owner| owner == repo_id)
                {
                    self.window_to_repo.remove(&label);
                }
            }
        }
    }

    pub(super) fn window_label_for_repo_locked(&self, repo_id: &str) -> Option<String> {
        self.repo_to_windows
            .get(repo_id)
            .and_then(|labels| labels.first())
            .cloned()
    }

    pub(super) fn repo_id_for_window_locked(&self, window_label: &str) -> Option<String> {
        self.window_to_repo.get(window_label).cloned()
    }
}

/// 并发打开保留位 RAII 守卫：打开失败、取消、panic 或 Future 提前 Drop 时自动回收占位，绝不留僵尸条目
pub(super) struct OpenReservationGuard<'a> {
    pub(super) window_bindings: &'a StdMutex<WindowBindingState>,
    pub(super) repo_id: String,
    pub(super) window_label: String,
    pub(super) reservation_id: u64,
    pub(super) disarmed: bool,
}

impl OpenReservationGuard<'_> {
    pub(super) fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for OpenReservationGuard<'_> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let notify = {
            let mut state = lock_mutex(self.window_bindings);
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
            // 开窗保留位未提交即释放时，恢复被该保留位认领的 Clone 待交付记录，确保重试仍受物理身份核验保护（I-R2-P1-04）
            for entry in &mut state.pending_clone_deliveries {
                if entry.claimed_by_reservation_id == Some(self.reservation_id) {
                    entry.claimed_by_reservation_id = None;
                }
            }
            state.signal_state_change_locked()
        };
        notify.notify_waiters();
    }
}

/// 一次关仓、窗口切仓或最后窗口引用解除后一次性原子摘除的会话资源：
/// 对应会话令牌在摘除前已置为关闭，具体 `watcher` 实例已按精确 `session_generation` 摘除并触发非阻塞 `stop()`，
/// 调用方可在锁外执行 `wait_for_watcher_stop().await`，严禁再按 `repo_id` 二次查找（P1-05）。
#[derive(Debug)]
pub struct ClosedRepoSession {
    /// 被关闭的仓库唯一标识
    pub repo_id: String,
    /// 被关闭会话的精确全局单调代次
    pub session_generation: u64,
    /// 已原子标记为关闭失效的会话令牌
    pub session_token: Option<Arc<RepoSessionToken>>,
    /// 被摘除的仓库句柄（若仓库当时处于已初始化状态）
    pub handle: Option<Arc<RepoHandle>>,
    /// 对应本次会话代次被一次性摘除的具体 watcher 实例
    pub watcher: Option<Arc<crate::watcher::RepoWatcher>>,
}

impl ClosedRepoSession {
    /// 在锁外等待本次被摘除的具体 watcher 实例彻底退出，绝不再按 `repo_id` 二次查找（消除错代停机竞态）
    pub async fn wait_for_watcher_stop(&self) {
        if let Some(ref watcher) = self.watcher {
            watcher.stop_and_wait().await;
        }
    }
}

/// 原子摘除阶段暂存的数据（在释放全部内部锁后转为 `ClosedRepoSession` 并执行锁外收尾）
pub(super) struct DetachRepoPlan {
    pub(super) repo_id: String,
    pub(super) session_generation: u64,
    pub(super) session_token: Option<Arc<RepoSessionToken>>,
    pub(super) handle: Option<Arc<RepoHandle>>,
    pub(super) watcher: Option<Arc<crate::watcher::RepoWatcher>>,
}

/// 两阶段窗口聚焦/开窗的预备结果（P1-01：使开窗保留位全程覆盖 watcher 启动与真实 Webview 建窗）
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum WindowFocusPreparation {
    /// 仓库已绑定既有窗口，可直接聚焦（附带最新句柄与快照）
    FocusedExisting {
        response: WindowFocusResponse,
        handle: Arc<RepoHandle>,
    },
    /// 同仓正处于并发开窗保留期（含 watcher 启动或真实建窗尚未完成），直接返回 `ReservedConcurrent`
    ReservedConcurrent { response: WindowFocusResponse },
    /// 新窗口已打开句柄并持续持有保留位：
    /// 调用方应在启动 watcher 与创建真实 Webview 窗口全部成功后调用 `commit().await` 一次性提交绑定与最近记录；
    /// 任一步失败调用 `rollback()` / `rollback_and_wait().await` 或直接 Drop 均自动回滚保留位与未引用资源。
    ReservedNew(PendingWindowOpen),
}

/// Clone 交付后登记的完整物理仓库身份、操作代次与精确会话代次预期（用于开窗全流程阻断跨路径与同路径目录掉包，I-R2-P1-04 / I-R2-P1-05）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneDeliveryExpectation {
    pub raw_target_path: PathBuf,
    pub canonical_worktree_root: PathBuf,
    pub canonical_git_dir: PathBuf,
    pub canonical_common_dir: PathBuf,
    pub expected_repo_id: String,
    pub session_generation: u64,
    pub operation_id: String,
    pub clone_generation: u64,
    pub worktree_identity: crate::platform::FileIdentity,
    pub git_dir_identity: crate::platform::FileIdentity,
    pub common_dir_identity: crate::platform::FileIdentity,
}

/// Clone 交付后待首次开窗接管提交核验的预期上下文（严格绑定操作代次、物理节点身份、精确会话代次与在途保留位，I-R2-P1-04 / I-R2-P1-05）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ExpectedCloneDelivery {
    pub(super) raw_target_path: PathBuf,
    pub(super) canonical_worktree_root: PathBuf,
    pub(super) canonical_git_dir: PathBuf,
    pub(super) canonical_common_dir: PathBuf,
    pub(super) expected_repo_id: String,
    pub(super) session_generation: u64,
    pub(super) operation_id: String,
    pub(super) clone_generation: u64,
    pub(super) worktree_identity: crate::platform::FileIdentity,
    pub(super) git_dir_identity: crate::platform::FileIdentity,
    pub(super) common_dir_identity: crate::platform::FileIdentity,
    /// 当前正承接该交付预期的开窗保留位 ID（提交前保留记录，回滚时清零恢复）
    pub(super) claimed_by_reservation_id: Option<u64>,
}

impl ExpectedCloneDelivery {
    pub(super) fn matches_input_paths(
        &self,
        raw_input: &Path,
        abs_input: Option<&Path>,
        canonical_wt: Option<&Path>,
    ) -> bool {
        self.raw_target_path == raw_input
            || self.canonical_worktree_root == raw_input
            || abs_input
                .is_some_and(|p| self.raw_target_path == p || self.canonical_worktree_root == p)
            || canonical_wt
                .is_some_and(|p| self.raw_target_path == p || self.canonical_worktree_root == p)
    }
}

/// 两阶段开窗前置失败结果（若命中 Clone 交付漂移，随错误一并返回精确代次的已摘除会话供上层完成完整回收）
#[derive(Debug)]
pub struct FocusOrOpenFailure {
    pub error: AppError,
    pub closed_session: Option<ClosedRepoSession>,
}

impl FocusOrOpenFailure {
    pub(super) fn boxed(error: AppError, closed_session: Option<ClosedRepoSession>) -> Box<Self> {
        Box::new(Self {
            error,
            closed_session,
        })
    }
}
