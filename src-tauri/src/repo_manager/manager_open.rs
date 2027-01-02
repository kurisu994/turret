use super::*;
impl RepoManager {
    /// 打开本地 Git 仓库并返回共享句柄与最新快照：
    /// 同一物理仓库的工作区根目录、子目录、相对路径、`.git` 别名或符号链接并发打开时原子收敛到同一 `Arc<RepoHandle>`；
    /// 关闭后重开时若旧句柄正持有活动写任务则复用同一写队列并推进新会话代次，无写任务时签发全新句柄与新会话代次并保持版本单调递增。
    pub async fn open_repo_handle(
        &self,
        path: &Path,
        cancel: Option<&CancellationToken>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        self.open_repo_handle_internal(path, cancel, None).await
    }
}
impl RepoManager {
    /// 使用首次解析并冻结的规范仓库身份打开共享句柄（P1-02）：
    /// 打开前后均强制复核实时 worktree、gitdir、common_dir 与 `repo_id` 精确一致，拒绝任何打开期身份漂移。
    pub async fn open_repo_handle_with_expected_identity(
        &self,
        expected: CanonicalRepoPaths,
        cancel: Option<&CancellationToken>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                "Repository open cancelled before identity verification",
                None,
                None,
            ));
        }
        let expected_repo_id = derive_repo_id(&expected.git_dir);
        verify_live_canonical_identity_async(expected.clone(), expected_repo_id, None, None)
            .await?;
        self.open_repo_handle_for_canonical(expected, cancel, None)
            .await
    }
}
impl RepoManager {
    pub(super) async fn open_repo_handle_internal(
        &self,
        path: &Path,
        cancel: Option<&CancellationToken>,
        post_scan_hook: Option<PostScanHook>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                "Repository open cancelled before path resolution",
                None,
                None,
            ));
        }

        let input_path = path.to_path_buf();
        let canonical =
            tokio::task::spawn_blocking(move || resolve_canonical_repo_paths(&input_path))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining canonical repository path resolution task: {err}"
                    ))
                })??;

        self.open_repo_handle_for_canonical(canonical, cancel, post_scan_hook)
            .await
    }
}
impl RepoManager {
    async fn open_repo_handle_for_canonical(
        &self,
        canonical: CanonicalRepoPaths,
        cancel: Option<&CancellationToken>,
        mut post_scan_hook: Option<PostScanHook>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        let repo_id = derive_repo_id(&canonical.git_dir);
        let coordinator = self.get_or_create_coordinator(&repo_id);

        for _attempt in 0..4usize {
            let cell = {
                let mut map = lock_mutex(&self.registry);
                let slot = map
                    .entry(repo_id.clone())
                    .or_insert_with(|| Arc::new(OnceCell::new()));
                Arc::clone(slot)
            };

            // 已初始化且未关闭的仓库直接复用共享句柄（校验身份未漂移，非写期间执行实时只读刷新以感知外部写入）
            if let Some(existing) = cell.get() {
                if existing.is_closed() {
                    continue;
                }
                let handle = Arc::clone(existing);
                handle.verify_matches_canonical(&canonical, None)?;
                let snapshot = if handle.is_write_active() {
                    handle.verify_live_worktree_identity_async(None).await?;
                    handle.latest_snapshot()
                } else {
                    handle.refresh_snapshot(cancel).await?
                };
                if handle.is_closed() {
                    continue;
                }
                return Ok((handle, snapshot));
            }

            let env_state = self.env_state.clone();
            let git_env_overrides = Arc::clone(&self.git_env_overrides);
            let isolated_trash_policy = Arc::clone(&self.isolated_trash_policy);
            let version_listeners = Arc::clone(&self.version_listeners);
            let undo_stack = Arc::clone(&self.undo_stack);
            let init_repo_id = repo_id.clone();
            let init_canonical = canonical.clone();
            let init_coordinator = Arc::clone(&coordinator);
            let reused_live = Arc::new(AtomicBool::new(false));
            let reused_flag = Arc::clone(&reused_live);
            let hook_for_init = post_scan_hook.take();

            let init_result = cell
                .get_or_try_init(|| async move {
                    if let Some(live) = init_coordinator.upgrade_live_handle() {
                        if live.matches_canonical(&init_canonical)
                            && (live.is_session_active() || init_coordinator.has_active_writes())
                        {
                            if live.is_closed() {
                                let _ = live.reopen_session();
                            }
                            reused_flag.store(true, Ordering::SeqCst);
                            return Ok::<Arc<RepoHandle>, AppError>(live);
                        }
                    }

                    let (hint_state, hint_index) = init_coordinator.next_open_version_hints();
                    let expected_identity = init_canonical.to_frozen_identity();
                    let initial_extra_envs = lock_mutex(&git_env_overrides).clone();
                    let scan = scan_repo_snapshot_with_expected_identity_and_envs(
                        &init_repo_id,
                        &init_canonical.worktree_root,
                        Some(&expected_identity),
                        hint_state,
                        hint_index,
                        &env_state,
                        &initial_extra_envs,
                        cancel,
                    )
                    .await?;
                    verify_initial_scan_identity(&init_canonical, &init_repo_id, &scan)?;

                    if let Some(hook) = hook_for_init {
                        tokio::task::spawn_blocking(hook).await.map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining initial open post-scan test hook: {err}"
                            ))
                        })?;
                    }

                    // P1-02：首次打开在发布句柄与初始快照前必须执行实时规范身份复核，杜绝打开期漂移建句柄
                    verify_live_canonical_identity_async(
                        init_canonical.clone(),
                        init_repo_id.clone(),
                        None,
                        None,
                    )
                    .await?;

                    let (handle, reused) = RepoHandle::create_or_reuse_with_coordinator(
                        init_canonical,
                        scan,
                        init_coordinator,
                        super::handle::RepoHandleRuntimeDeps {
                            env_state,
                            git_env_overrides,
                            isolated_trash_policy,
                            version_listeners,
                            undo_stack,
                        },
                    );
                    if reused {
                        reused_flag.store(true, Ordering::SeqCst);
                    }
                    Ok::<Arc<RepoHandle>, AppError>(handle)
                })
                .await;

            match init_result {
                Ok(handle_ref) => {
                    let handle = Arc::clone(handle_ref);
                    if handle.is_closed() {
                        continue;
                    }
                    handle.verify_matches_canonical(&canonical, None)?;
                    let snapshot = if reused_live.load(Ordering::SeqCst) {
                        if handle.is_write_active() {
                            handle.verify_live_worktree_identity_async(None).await?;
                            handle.latest_snapshot()
                        } else {
                            handle.refresh_snapshot(cancel).await?
                        }
                    } else {
                        handle.latest_snapshot()
                    };
                    if handle.is_closed() {
                        continue;
                    }
                    return Ok((handle, snapshot));
                }
                Err(err) => {
                    self.cleanup_uninitialized_slot(&repo_id, &cell);
                    return Err(err);
                }
            }
        }

        Err(AppError::stale_state(
            format!(
                "Repository '{}' was closed concurrently during open; retry open",
                canonical.worktree_root.display()
            ),
            None,
            None,
            None,
        ))
    }
}
impl RepoManager {
    /// 打开本地 Git 仓库并返回当前状态快照
    pub async fn open_repo(
        &self,
        path: &Path,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        let (_handle, snapshot) = self.open_repo_handle(path, cancel).await?;
        Ok(snapshot)
    }
}
impl RepoManager {
    /// 根据 `repo_id` 查找已注册且未关闭的共享仓库句柄
    pub fn get_handle(&self, repo_id: &str) -> Result<Arc<RepoHandle>, AppError> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::invalid_input("Repository id must not be empty"));
        }
        let cell = {
            let map = lock_mutex(&self.registry);
            map.get(trimmed).cloned()
        };
        cell.and_then(|slot| slot.get().cloned())
            .filter(|handle| handle.is_session_active())
            .ok_or_else(|| {
                AppError::invalid_input(format!("Repository is not registered or open: {trimmed}"))
            })
    }
}
impl RepoManager {
    /// 查询指定 `(repo_id, session_generation)` 是否为当前管理器中仍处于打开且未关闭的活动会话（P1-07）
    pub fn is_session_active(&self, repo_id: &str, session_generation: u64) -> bool {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() || session_generation == 0 {
            return false;
        }
        self.get_handle(trimmed).is_ok_and(|handle| {
            handle.is_session_active() && handle.session_generation() == session_generation
        })
    }
}
impl RepoManager {
    /// 获取指定已打开仓库的实时只读快照；当仓库处于 `needs_recovery` 状态时自动执行受串行写队列保护的恢复重扫并解除阻塞标记（RES-R1-P1-01）
    pub async fn get_snapshot(
        &self,
        repo_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = self.get_handle(repo_id)?;
        if handle.needs_recovery() {
            handle.recover_snapshot(cancel).await
        } else {
            handle.refresh_snapshot(cancel).await
        }
    }
}
impl RepoManager {
    /// 实时只读获取指定仓库的固定 Index 快照（绝不占写锁）
    pub async fn read_fixed_index_snapshot(
        &self,
        repo_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<FixedIndexSnapshot, AppError> {
        let handle = self.get_handle(repo_id)?;
        handle.read_fixed_index_snapshot(cancel).await
    }
}
impl RepoManager {
    /// 订阅指定已打开仓库的单调版本快照广播通道
    pub fn subscribe(&self, repo_id: &str) -> Result<watch::Receiver<RepoSnapshot>, AppError> {
        let handle = self.get_handle(repo_id)?;
        Ok(handle.subscribe())
    }
}
impl RepoManager {
    /// 列出当前已打开的全部仓库 `repo_id`
    pub fn list_open_repo_ids(&self) -> Vec<String> {
        let map = lock_mutex(&self.registry);
        let mut ids: Vec<String> = map
            .iter()
            .filter_map(|(id, slot)| {
                slot.get()
                    .filter(|h| h.is_session_active())
                    .map(|_| id.clone())
            })
            .collect();
        ids.sort();
        ids
    }
}
