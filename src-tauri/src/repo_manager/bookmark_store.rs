use super::*;

/// 书签临时文件独占清理守卫：仅在 `create_new` 成功后激活，替换前若失败自动清理临时文件
pub(super) struct OwnedBookmarkTempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl OwnedBookmarkTempFileGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedBookmarkTempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 从磁盘读取书签存储文件（P0-05 / W3A-R3-P1-12）：
/// - 仅文件不存在（`ErrorKind::NotFound`）时初始化空存储；
/// - 真实 I/O 错误、JSON 损坏、结构不合法、未知 `schema_version` 均区分返回明确错误并完整保留磁盘原文件，绝不静默返回空存储。
pub(super) fn read_bookmark_store_file(
    store_path: &Path,
    lock_key: Option<usize>,
    op_label: &str,
) -> Result<BookmarkStoreSnapshot, AppError> {
    #[cfg(test)]
    crate::desktop::AppState::record_test_bookmark_access_by_lock(
        lock_key, op_label, store_path, false,
    );
    #[cfg(not(test))]
    let _ = (lock_key, op_label);

    let bytes = match crate::desktop::expected_isolated_app_data_dir_identity_for_file(store_path)?
    {
        Some(expected_dir_identity) => {
            // D0 隔离模式：严格通过固定目录句柄与非跟随单硬链接读取防逃逸（P0-01）
            match platform::read_pinned_regular_file_nofollow(store_path, expected_dir_identity) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Ok(empty_bookmark_store()),
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed to read bookmark store '{}' (original file preserved): {err}",
                        store_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "bookmark_store_io_error",
                    })));
                }
            }
        }
        None => {
            // 非隔离生产模式：100% 沿用基线 fs::read 读取路径（P2-01）
            match fs::read(store_path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    return Ok(empty_bookmark_store());
                }
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed to read bookmark store '{}' (original file preserved): {err}",
                        store_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "bookmark_store_io_error",
                    })));
                }
            }
        }
    };

    let raw_value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|err| {
        AppError::serialization_error(format!(
            "Bookmark store '{}' contains corrupt or unreadable JSON (original file preserved): {err}",
            store_path.display()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "bookmark_store_corrupt_json",
        }))
    })?;

    let Some(obj) = raw_value.as_object() else {
        return Err(AppError::serialization_error(format!(
            "Bookmark store '{}' root value must be a JSON object (original file preserved)",
            store_path.display()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "bookmark_store_corrupt_structure",
        })));
    };

    match obj.get("schemaVersion") {
        Some(ver_val) => {
            let Some(found_ver) = ver_val.as_u64() else {
                return Err(AppError::serialization_error(format!(
                    "Bookmark store '{}' has non-integer schemaVersion (original file preserved)",
                    store_path.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "bookmark_store_invalid_schema_version",
                })));
            };
            if found_ver != u64::from(BOOKMARK_STORE_SCHEMA_VERSION) {
                return Err(AppError::invalid_input(format!(
                    "Unsupported bookmark store schema_version {found_ver} in '{}' (expected {}, original file preserved)",
                    store_path.display(),
                    BOOKMARK_STORE_SCHEMA_VERSION
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "bookmark_store_unsupported_schema_version",
                    "foundSchemaVersion": found_ver,
                    "expectedSchemaVersion": BOOKMARK_STORE_SCHEMA_VERSION,
                })));
            }
        }
        None => {
            return Err(AppError::serialization_error(format!(
                "Bookmark store '{}' is missing required schemaVersion field (original file preserved)",
                store_path.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "bookmark_store_missing_schema_version",
            })));
        }
    }

    let mut parsed: BookmarkStoreSnapshot = serde_json::from_value(raw_value).map_err(|err| {
        AppError::serialization_error(format!(
            "Bookmark store '{}' has incompatible structure (original file preserved): {err}",
            store_path.display()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "bookmark_store_corrupt_structure",
        }))
    })?;

    if parsed.schema_version != BOOKMARK_STORE_SCHEMA_VERSION {
        return Err(AppError::invalid_input(format!(
            "Unsupported bookmark store schema_version {} in '{}' (expected {}, original file preserved)",
            parsed.schema_version,
            store_path.display(),
            BOOKMARK_STORE_SCHEMA_VERSION
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "bookmark_store_unsupported_schema_version",
            "foundSchemaVersion": parsed.schema_version,
            "expectedSchemaVersion": BOOKMARK_STORE_SCHEMA_VERSION,
        })));
    }

    sanitize_bookmark_store(&mut parsed);
    Ok(parsed)
}

/// 最近打开仓库待落盘记录信息（与 `RepoHandle` 解耦以便安全传入 `spawn_blocking`）
pub(super) struct RecentRepoWriteSpec {
    worktree_path: String,
    canonical_git_dir_path: String,
    display_name: String,
    dedup_key: String,
}

impl RecentRepoWriteSpec {
    pub(super) fn from_handle(handle: &RepoHandle) -> Self {
        let worktree_path = canonical_path_to_string(handle.worktree_root());
        let canonical_git_dir_path = canonical_path_to_string(handle.git_dir());
        let display_name = default_repo_display_name(handle.worktree_root());
        let dedup_key = canonical_dedup_key(&canonical_git_dir_path);
        Self {
            worktree_path,
            canonical_git_dir_path,
            display_name,
            dedup_key,
        }
    }
}

pub(super) fn store_bookmark_error(slot: &StdMutex<Option<AppError>>, err: &AppError) {
    *lock_mutex(slot) = Some(err.clone());
}

pub(super) fn clear_bookmark_error_slot(slot: &StdMutex<Option<AppError>>) {
    *lock_mutex(slot) = None;
}

/// 磁盘侧读取书签存储文件并同步更新最近错误槽（遇损坏/未知版本/I/O 错误保留原文件）
pub(super) fn load_bookmark_store_on_disk(
    raw_dir: &Path,
    open_handles: &[Arc<RepoHandle>],
    bookmark_lock: &StdMutex<()>,
    last_error_slot: &StdMutex<Option<AppError>>,
) -> Result<BookmarkStoreSnapshot, AppError> {
    let validated_dir = validate_bookmark_data_dir(raw_dir, open_handles)?;
    let store_path = validated_dir.join(BOOKMARK_STORE_FILE_NAME);
    let lock_key = Some(bookmark_lock as *const StdMutex<()> as usize);
    let _lock = lock_mutex(bookmark_lock);
    match read_bookmark_store_file(&store_path, lock_key, "bookmarks_list") {
        Ok(store) => {
            clear_bookmark_error_slot(last_error_slot);
            Ok(store)
        }
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            Err(err)
        }
    }
}

/// 磁盘侧更新最近打开记录（遇损坏/未知版本/I/O 错误直接拒绝并返回错误，绝不覆写磁盘原文件）
pub(super) fn record_recent_repo_on_disk(
    raw_dir: &Path,
    open_handles: &[Arc<RepoHandle>],
    bookmark_lock: &StdMutex<()>,
    last_error_slot: &StdMutex<Option<AppError>>,
    spec: RecentRepoWriteSpec,
) -> Result<(), AppError> {
    let validated_dir = validate_bookmark_data_dir(raw_dir, open_handles)?;
    let store_path = validated_dir.join(BOOKMARK_STORE_FILE_NAME);
    let lock_key = Some(bookmark_lock as *const StdMutex<()> as usize);
    let _lock = lock_mutex(bookmark_lock);
    let mut store = match read_bookmark_store_file(&store_path, lock_key, "bookmarks_list") {
        Ok(store) => store,
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            return Err(err);
        }
    };

    let max_existing = store
        .recents
        .iter()
        .map(|r| r.last_opened_at_ms)
        .max()
        .unwrap_or(0);
    let last_opened_at_ms = now_unix_ms()
        .max(max_existing.saturating_add(1))
        .min(MAX_JS_SAFE_INT);

    store
        .recents
        .retain(|entry| canonical_dedup_key(&entry.canonical_git_dir_path) != spec.dedup_key);
    store.recents.insert(
        0,
        RecentRepoEntry {
            worktree_path: spec.worktree_path,
            canonical_git_dir_path: spec.canonical_git_dir_path,
            display_name: spec.display_name,
            last_opened_at_ms,
        },
    );
    store
        .recents
        .sort_by_key(|entry| std::cmp::Reverse(entry.last_opened_at_ms));
    if store.recents.len() > MAX_RECENT_REPOS {
        store.recents.truncate(MAX_RECENT_REPOS);
    }

    match write_bookmark_store_file(&store_path, &store, lock_key, "bookmarks_save") {
        Ok(()) => {
            clear_bookmark_error_slot(last_error_slot);
            Ok(())
        }
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            Err(err)
        }
    }
}

/// 将单次书签变更请求应用到已读取的 `BookmarkStoreSnapshot`（由同步与异步变更路径共用）
pub(super) fn apply_bookmark_mutation_to_store(
    store: &mut BookmarkStoreSnapshot,
    request: BookmarkMutationRequest,
    prepared_add: Option<(String, CanonicalRepoPaths)>,
) -> Result<(), AppError> {
    match request {
        BookmarkMutationRequest::AddBookmark { folder_id, .. } => {
            let (valid_name, canonical) = prepared_add.expect("prepared AddBookmark data");
            let target_folder_id = validate_optional_folder_id(folder_id, &store.folders)?;
            let canonical_worktree = canonical_path_to_string(&canonical.worktree_root);
            let canonical_git_dir = canonical_path_to_string(&canonical.git_dir);
            let dedup_key = canonical_dedup_key(&canonical_git_dir);

            if let Some(existing) = store
                .bookmarks
                .iter_mut()
                .find(|bm| canonical_dedup_key(&bm.canonical_git_dir_path) == dedup_key)
            {
                existing.name = valid_name;
                existing.worktree_path = canonical_worktree;
                existing.canonical_git_dir_path = canonical_git_dir;
                existing.folder_id = target_folder_id;
            } else {
                let next_order = u32::try_from(store.bookmarks.len()).unwrap_or(u32::MAX);
                store.bookmarks.push(BookmarkEntry {
                    id: format!("bm-{}", uuid::Uuid::new_v4().simple()),
                    name: valid_name,
                    worktree_path: canonical_worktree,
                    canonical_git_dir_path: canonical_git_dir,
                    folder_id: target_folder_id,
                    sort_order: next_order,
                    added_at_ms: now_unix_ms(),
                    summary: None,
                });
            }
        }
        BookmarkMutationRequest::UpdateBookmark {
            bookmark_id,
            name,
            folder_id,
        } => {
            let id = validate_non_empty_field(&bookmark_id, "bookmarkId")?;
            let valid_name = validate_non_empty_field(&name, "name")?;
            let target_folder_id = validate_optional_folder_id(folder_id, &store.folders)?;
            let Some(existing) = store.bookmarks.iter_mut().find(|bm| bm.id == id) else {
                return Err(AppError::invalid_input(format!("Bookmark not found: {id}")));
            };
            existing.name = valid_name;
            existing.folder_id = target_folder_id;
        }
        BookmarkMutationRequest::RemoveBookmark { bookmark_id } => {
            let id = validate_non_empty_field(&bookmark_id, "bookmarkId")?;
            store.bookmarks.retain(|bm| bm.id != id);
            normalize_sort_orders(store);
        }
        BookmarkMutationRequest::CreateFolder { name, parent_id } => {
            let valid_name = validate_non_empty_field(&name, "name")?;
            let target_parent_id = validate_optional_folder_id(parent_id, &store.folders)?;
            let new_id = format!("folder-{}", uuid::Uuid::new_v4().simple());
            if would_create_folder_cycle(&store.folders, &new_id, target_parent_id.as_deref()) {
                return Err(AppError::invalid_input(
                    "Creating folder would form a circular parent relationship",
                ));
            }
            let next_order = u32::try_from(store.folders.len()).unwrap_or(u32::MAX);
            store.folders.push(BookmarkFolder {
                id: new_id,
                name: valid_name,
                parent_id: target_parent_id,
                sort_order: next_order,
            });
        }
        BookmarkMutationRequest::RenameFolder { folder_id, name } => {
            let id = validate_non_empty_field(&folder_id, "folderId")?;
            let valid_name = validate_non_empty_field(&name, "name")?;
            let Some(folder) = store.folders.iter_mut().find(|f| f.id == id) else {
                return Err(AppError::invalid_input(format!(
                    "Bookmark folder not found: {id}"
                )));
            };
            folder.name = valid_name;
        }
        BookmarkMutationRequest::RemoveFolder { folder_id } => {
            let id = validate_non_empty_field(&folder_id, "folderId")?;
            if let Some(pos) = store.folders.iter().position(|f| f.id == id) {
                let removed = store.folders.remove(pos);
                let promoted_parent = removed.parent_id;
                for folder in &mut store.folders {
                    if folder.parent_id.as_deref() == Some(id.as_str()) {
                        folder.parent_id = promoted_parent.clone();
                    }
                }
                for bookmark in &mut store.bookmarks {
                    if bookmark.folder_id.as_deref() == Some(id.as_str()) {
                        bookmark.folder_id = promoted_parent.clone();
                    }
                }
                normalize_sort_orders(store);
            }
        }
        BookmarkMutationRequest::Reorder {
            folder_ids,
            bookmark_ids,
        } => {
            if !folder_ids.is_empty() {
                apply_reorder_ids(
                    &mut store.folders,
                    &folder_ids,
                    |f: &BookmarkFolder| f.id.as_str(),
                    "folder",
                )?;
            }
            if !bookmark_ids.is_empty() {
                apply_reorder_ids(
                    &mut store.bookmarks,
                    &bookmark_ids,
                    |b: &BookmarkEntry| b.id.as_str(),
                    "bookmark",
                )?;
            }
            normalize_sort_orders(store);
        }
    }
    Ok(())
}

/// 磁盘侧执行书签变更并原子落盘（遇损坏/未知版本/I/O 错误直接返回并保留原文件）
pub(super) fn mutate_bookmark_store_on_disk(
    raw_dir: &Path,
    open_handles: &[Arc<RepoHandle>],
    bookmark_lock: &StdMutex<()>,
    last_error_slot: &StdMutex<Option<AppError>>,
    request: BookmarkMutationRequest,
    prepared_add: Option<(String, CanonicalRepoPaths)>,
) -> Result<BookmarkStoreSnapshot, AppError> {
    let validated_dir = validate_bookmark_data_dir(raw_dir, open_handles)?;
    let store_path = validated_dir.join(BOOKMARK_STORE_FILE_NAME);
    let lock_key = Some(bookmark_lock as *const StdMutex<()> as usize);
    let _lock = lock_mutex(bookmark_lock);
    let mut store = match read_bookmark_store_file(&store_path, lock_key, "bookmarks_list") {
        Ok(store) => store,
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            return Err(err);
        }
    };
    apply_bookmark_mutation_to_store(&mut store, request, prepared_add)?;
    sanitize_bookmark_store(&mut store);
    match write_bookmark_store_file(&store_path, &store, lock_key, "bookmarks_save") {
        Ok(()) => {
            clear_bookmark_error_slot(last_error_slot);
            Ok(store)
        }
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            Err(err)
        }
    }
}

/// 采用同目录独占临时文件 + `sync_all` + 平台原生原子替换写入 `bookmarks.json`
pub(super) fn write_bookmark_store_file(
    store_path: &Path,
    store: &BookmarkStoreSnapshot,
    lock_key: Option<usize>,
    op_label: &str,
) -> Result<(), AppError> {
    #[cfg(test)]
    crate::desktop::AppState::record_test_bookmark_access_by_lock(
        lock_key, op_label, store_path, true,
    );
    #[cfg(not(test))]
    let _ = (lock_key, op_label);

    let parent = store_path
        .parent()
        .ok_or_else(|| AppError::io_error("Bookmark store path has no parent directory"))?;
    let pinned_dir =
        match crate::desktop::expected_isolated_app_data_dir_identity_for_file(store_path)? {
            Some(expected_dir_identity) => Some(
                platform::verify_pinned_regular_file_target_for_write(
                    store_path,
                    expected_dir_identity,
                )
                .map_err(|err| {
                    AppError::io_error(format!(
                        "Failed to verify bookmark data directory '{}' before write: {err}",
                        parent.display()
                    ))
                })?,
            ),
            None => {
                // 非隔离生产模式：100% 沿用基线建目录与原子替换路径（P2-01）
                fs::create_dir_all(parent).map_err(|err| {
                    AppError::io_error(format!(
                        "Failed to create bookmark data directory '{}': {err}",
                        parent.display()
                    ))
                })?;
                None
            }
        };

    let bytes = serde_json::to_vec_pretty(store).map_err(|err| {
        AppError::serialization_error(format!("Failed to serialize bookmark store JSON: {err}"))
    })?;

    let seq = NEXT_BOOKMARK_TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    let tmp_path = parent.join(format!(".bookmarks.{pid}.{seq}.{nonce}.tmp"));

    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| {
            AppError::io_error(format!(
                "Failed to create temporary bookmark store file '{}': {err}",
                tmp_path.display()
            ))
        })?;
    let mut guard = OwnedBookmarkTempFileGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    file.write_all(&bytes).map_err(|err| {
        AppError::io_error(format!(
            "Failed to write temporary bookmark store file '{}': {err}",
            tmp_path.display()
        ))
    })?;
    file.flush().map_err(|err| {
        AppError::io_error(format!(
            "Failed to flush temporary bookmark store file '{}': {err}",
            tmp_path.display()
        ))
    })?;
    file.sync_all().map_err(|err| {
        AppError::io_error(format!(
            "Failed to sync temporary bookmark store file '{}': {err}",
            tmp_path.display()
        ))
    })?;
    drop(file);

    match pinned_dir {
        Some(ref pinned) => {
            platform::atomic_replace_pinned_regular_file(pinned, &tmp_path, store_path)
        }
        None => platform::atomic_replace_file(&tmp_path, store_path),
    }
    .map_err(|err| {
        AppError::io_error(format!(
            "Failed to atomically replace bookmark store '{}': {err}",
            store_path.display()
        ))
    })?;
    guard.disarm();
    Ok(())
}
