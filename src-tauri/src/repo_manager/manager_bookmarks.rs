use super::*;
impl RepoManager {
    /// 同步记录指定仓库句柄到持久化最近打开列表，遇到损坏书签、未知 schema 或 I/O 错误时保留原文件并记录/返回错误（P0-05 / P0-06）：
    /// 若管理器尚未显式配置 `data_dir`（如未注入临时目录的旧测试），跳过落盘直接返回 `Ok(())`，绝不污染宿主用户应用数据目录。
    pub fn try_record_recent_repo(&self, handle: &RepoHandle) -> Result<(), AppError> {
        let Some(raw_dir) = self.configured_data_dir() else {
            return Ok(());
        };
        let open_handles = self.snapshot_open_handles();
        let entry_info = RecentRepoWriteSpec::from_handle(handle);
        record_recent_repo_on_disk(
            &raw_dir,
            &open_handles,
            &self.bookmark_lock,
            &self.last_bookmark_error,
            entry_info,
        )
    }
}
impl RepoManager {
    /// 异步非阻塞记录指定仓库句柄到持久化最近打开列表（磁盘读写在 `spawn_blocking` 中执行，P0-05 / P0-06 / P2-07）
    pub async fn record_recent_repo_async(&self, handle: &RepoHandle) -> Result<(), AppError> {
        let Some(raw_dir) = self.configured_data_dir() else {
            return Ok(());
        };
        let open_handles = self.snapshot_open_handles();
        let bookmark_lock = Arc::clone(&self.bookmark_lock);
        let last_err = Arc::clone(&self.last_bookmark_error);
        let entry_info = RecentRepoWriteSpec::from_handle(handle);

        tokio::task::spawn_blocking(move || {
            record_recent_repo_on_disk(
                &raw_dir,
                &open_handles,
                &bookmark_lock,
                &last_err,
                entry_info,
            )
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining recent repository persistence task: {err}"
            ))
        })?
    }
}
impl RepoManager {
    /// 记录指定仓库句柄到持久化最近打开列表（兼容入口；遇损坏书签文件绝不覆写，错误保留在 `last_bookmark_store_error()`）
    pub fn record_recent_repo(&self, handle: &RepoHandle) {
        if let Err(err) = self.try_record_recent_repo(handle) {
            eprintln!(
                "[turret:bookmarks] 跳过最近仓库落盘以保护书签文件: {}",
                err.message
            );
        }
    }
}
impl RepoManager {
    /// 同步读取持久化书签、分组文件夹与最近打开列表，并为有效仓库填充 `BookmarkRepoSummary`（兼容同步测试调用）
    pub fn list_bookmarks(&self) -> Result<BookmarkStoreSnapshot, AppError> {
        let open_handles = self.snapshot_open_handles();
        let raw_dir = self.resolve_bookmark_data_dir()?;
        let store = load_bookmark_store_on_disk(
            &raw_dir,
            &open_handles,
            &self.bookmark_lock,
            &self.last_bookmark_error,
        )?;
        Ok(self.enrich_bookmark_store(store, &open_handles))
    }
}
impl RepoManager {
    /// 异步非阻塞读取持久化书签、分组文件夹与最近打开列表（P2-07）：
    /// 磁盘读取在 `spawn_blocking` 中执行，书签仓库摘要经受监管子进程、超时保护与有界并发计算，绝不阻塞 Tokio 工作线程。
    pub async fn list_bookmarks_async(&self) -> Result<BookmarkStoreSnapshot, AppError> {
        let open_handles = self.snapshot_open_handles();
        let raw_dir = self.resolve_bookmark_data_dir()?;
        let bookmark_lock = Arc::clone(&self.bookmark_lock);
        let last_err = Arc::clone(&self.last_bookmark_error);
        let handles_for_load = open_handles.clone();

        let store = tokio::task::spawn_blocking(move || {
            load_bookmark_store_on_disk(&raw_dir, &handles_for_load, &bookmark_lock, &last_err)
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining bookmark store read task: {err}"))
        })??;

        Ok(self.enrich_bookmark_store_async(store, &open_handles).await)
    }
}
impl RepoManager {
    /// 同步变更持久化书签、分组文件夹或排序（真实 Git 身份校验、保留原始路径、损坏文件保护、原子落盘）并返回最新快照
    pub fn mutate_bookmarks(
        &self,
        request: BookmarkMutationRequest,
    ) -> Result<BookmarkStoreSnapshot, AppError> {
        let open_handles = self.snapshot_open_handles();
        let raw_dir = self.resolve_bookmark_data_dir()?;
        let timeout = self.bookmark_summary_timeout();

        // 若为新增书签，在持书签文件锁之前保留原始路径并执行真实 Git 仓库身份校验（P1-09 / P1-10）
        let prepared_add = match &request {
            BookmarkMutationRequest::AddBookmark {
                name,
                worktree_path,
                ..
            } => {
                let valid_name = validate_non_empty_field(name, "name")?;
                let valid_path = validate_non_empty_path_field(worktree_path, "worktreePath")?;
                let canonical = resolve_canonical_repo_paths(Path::new(&valid_path))?;
                let extra_envs = self.git_env_overrides();
                verify_real_git_repo_identity_sync(
                    &self.env_state,
                    &extra_envs,
                    &canonical,
                    timeout,
                )?;
                Some((valid_name, canonical))
            }
            _ => None,
        };

        let store = mutate_bookmark_store_on_disk(
            &raw_dir,
            &open_handles,
            &self.bookmark_lock,
            &self.last_bookmark_error,
            request,
            prepared_add,
        )?;

        Ok(self.enrich_bookmark_store(store, &open_handles))
    }
}
impl RepoManager {
    /// 异步非阻塞变更持久化书签、分组文件夹或排序并返回异步填充摘要后的最新快照（P0-05 / P1-09 / P1-10 / P2-07）
    pub async fn mutate_bookmarks_async(
        &self,
        request: BookmarkMutationRequest,
    ) -> Result<BookmarkStoreSnapshot, AppError> {
        let open_handles = self.snapshot_open_handles();
        let raw_dir = self.resolve_bookmark_data_dir()?;
        let timeout = self.bookmark_summary_timeout();

        let prepared_add = match &request {
            BookmarkMutationRequest::AddBookmark {
                name,
                worktree_path,
                ..
            } => {
                let valid_name = validate_non_empty_field(name, "name")?;
                let valid_path = validate_non_empty_path_field(worktree_path, "worktreePath")?;
                let path_buf = PathBuf::from(&valid_path);
                let canonical =
                    tokio::task::spawn_blocking(move || resolve_canonical_repo_paths(&path_buf))
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining bookmark repository path resolution task: {err}"
                            ))
                        })??;
                let extra_envs = self.git_env_overrides();
                verify_real_git_repo_identity_async(
                    &self.env_state,
                    &extra_envs,
                    &canonical,
                    timeout,
                )
                .await?;
                Some((valid_name, canonical))
            }
            _ => None,
        };

        let bookmark_lock = Arc::clone(&self.bookmark_lock);
        let last_err = Arc::clone(&self.last_bookmark_error);
        let handles_for_mutate = open_handles.clone();
        let store = tokio::task::spawn_blocking(move || {
            mutate_bookmark_store_on_disk(
                &raw_dir,
                &handles_for_mutate,
                &bookmark_lock,
                &last_err,
                request,
                prepared_add,
            )
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining bookmark mutation task: {err}"))
        })??;

        Ok(self.enrich_bookmark_store_async(store, &open_handles).await)
    }
}
impl RepoManager {
    fn snapshot_open_handles(&self) -> Vec<Arc<RepoHandle>> {
        let map = lock_mutex(&self.registry);
        map.values()
            .filter_map(|slot| slot.get().filter(|h| h.is_session_active()).cloned())
            .collect()
    }
}
impl RepoManager {
    fn enrich_bookmark_store(
        &self,
        mut store: BookmarkStoreSnapshot,
        open_handles: &[Arc<RepoHandle>],
    ) -> BookmarkStoreSnapshot {
        let open_by_key: HashMap<String, Arc<RepoHandle>> = open_handles
            .iter()
            .filter(|handle| handle.is_session_active())
            .map(|handle| {
                let key = canonical_dedup_key(&canonical_path_to_string(handle.git_dir()));
                (key, Arc::clone(handle))
            })
            .collect();
        let timeout = self.bookmark_summary_timeout();
        let extra_envs = self.git_env_overrides();

        for bookmark in &mut store.bookmarks {
            bookmark.summary = compute_bookmark_summary_sync(
                &self.env_state,
                &extra_envs,
                bookmark,
                open_by_key.get(&canonical_dedup_key(&bookmark.canonical_git_dir_path)),
                timeout,
            );
        }
        store
    }
}
impl RepoManager {
    async fn enrich_bookmark_store_async(
        &self,
        mut store: BookmarkStoreSnapshot,
        open_handles: &[Arc<RepoHandle>],
    ) -> BookmarkStoreSnapshot {
        if store.bookmarks.is_empty() {
            return store;
        }
        let open_by_key: HashMap<String, Arc<RepoHandle>> = open_handles
            .iter()
            .filter(|handle| handle.is_session_active())
            .map(|handle| {
                let key = canonical_dedup_key(&canonical_path_to_string(handle.git_dir()));
                (key, Arc::clone(handle))
            })
            .collect();
        let timeout = self.bookmark_summary_timeout();
        let extra_envs = self.git_env_overrides();
        let semaphore = Arc::new(Semaphore::new(BOOKMARK_SUMMARY_MAX_CONCURRENCY));
        let mut tasks = Vec::with_capacity(store.bookmarks.len());

        for (idx, bookmark) in store.bookmarks.iter().cloned().enumerate() {
            let sem = Arc::clone(&semaphore);
            let env_state = self.env_state.clone();
            let task_envs = extra_envs.clone();
            let open_handle = open_by_key
                .get(&canonical_dedup_key(&bookmark.canonical_git_dir_path))
                .cloned();
            tasks.push(tokio::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return (idx, None);
                };
                let summary = compute_bookmark_summary_async(
                    env_state,
                    task_envs,
                    bookmark,
                    open_handle,
                    timeout,
                )
                .await;
                (idx, summary)
            }));
        }

        for task in tasks {
            if let Ok((idx, summary)) = task.await {
                if let Some(slot) = store.bookmarks.get_mut(idx) {
                    slot.summary = summary;
                }
            }
        }
        store
    }
}
impl RepoManager {
    pub(super) fn cleanup_uninitialized_slot(
        &self,
        repo_id: &str,
        cell: &Arc<OnceCell<Arc<RepoHandle>>>,
    ) {
        let mut map = lock_mutex(&self.registry);
        let should_remove = map.get(repo_id).is_some_and(|existing| {
            Arc::ptr_eq(existing, cell)
                && !existing.initialized()
                && Arc::strong_count(existing) == 2
        });
        if should_remove {
            map.remove(repo_id);
        }
    }
}
