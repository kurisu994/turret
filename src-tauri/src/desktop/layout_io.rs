use super::*;

/// 在指定应用数据目录内按 `(window_kind, repo_id)` 独立原子持久化布局快照（严禁写入任何 Git 仓库目录；校验窗口写入方、代次、单调写入序号与读取基线版本防旧覆新）
pub fn layout_save_in_dir(
    app_data_dir: &std::path::Path,
    layout: ipc::LayoutSnapshot,
) -> Result<(), ipc::AppError> {
    layout_save_in_dir_with_writer(app_data_dir, layout, atomic_write_layout_store)
}

/// 在指定 `AppState` 与应用数据目录内原子持久化布局快照并同步记录同实例数据目录访问审计（W3A-R3-P1-12）
pub(super) fn layout_save_in_state_with_dir(
    state: &AppState,
    app_data_dir: &std::path::Path,
    layout: ipc::LayoutSnapshot,
) -> Result<(), ipc::AppError> {
    layout_save_in_dir_with_writer_and_state(app_data_dir, layout, Some(state), |path, bytes| {
        super::layout::atomic_write_layout_store_with_state(path, bytes, state)
    })
}

/// 可注入磁盘写函数的布局保存核心实现（供生产原子替换与单测确定性模拟普通 I/O 失败共用同一校验路径）
pub(crate) fn layout_save_in_dir_with_writer<W>(
    app_data_dir: &std::path::Path,
    layout: ipc::LayoutSnapshot,
    write_store: W,
) -> Result<(), ipc::AppError>
where
    W: FnOnce(&std::path::Path, &[u8]) -> Result<(), ipc::AppError>,
{
    layout_save_in_dir_with_writer_and_state(app_data_dir, layout, None, write_store)
}

fn layout_save_in_dir_with_writer_and_state<W>(
    app_data_dir: &std::path::Path,
    mut layout: ipc::LayoutSnapshot,
    state_opt: Option<&AppState>,
    write_store: W,
) -> Result<(), ipc::AppError>
where
    W: FnOnce(&std::path::Path, &[u8]) -> Result<(), ipc::AppError>,
{
    let validated_dir = validate_layout_app_data_dir(app_data_dir)?;
    layout.repo_id = normalize_layout_repo_id(layout.repo_id.as_deref());
    validate_layout_snapshot_for_save(&layout)?;
    layout.writer_id = layout.writer_id.map(|writer| writer.trim().to_string());

    // 提取并规范化写入者声明的读取基线版本（CAS 前置条件），不将其持久化进布局条目正文
    let expected_base_writer = layout
        .expected_base_writer_id
        .take()
        .map(|writer| writer.trim().to_string());
    let expected_base_epoch = layout.expected_base_epoch.take();
    let expected_base_seq = layout.expected_base_sequence.take();

    let storage_key = layout_storage_key(layout.window_kind, layout.repo_id.as_deref());
    let layout_value = serde_json::to_value(&layout).map_err(|err| {
        ipc::AppError::serialization_error(format!("Failed to serialize layout snapshot: {err}"))
    })?;

    let _guard = lock_mutex(shared_layout_store_lock());
    let store_path = validated_dir.join(LAYOUT_STORE_FILE_NAME);
    let read_outcome = match state_opt {
        Some(state) => super::layout::read_layout_store_file_with_state(&store_path, state)?,
        None => read_layout_store_file(&store_path)?,
    };
    let mut store = match read_outcome {
        ReadLayoutStoreOutcome::Loaded(existing) => existing,
        ReadLayoutStoreOutcome::NotFound | ReadLayoutStoreOutcome::CorruptJson => LayoutStoreFile {
            version: LAYOUT_STORE_SCHEMA_VERSION,
            entries: HashMap::new(),
            write_sequences: HashMap::new(),
            write_epochs: HashMap::new(),
            writer_ids: HashMap::new(),
        },
    };

    // 提取已落盘的 (writer_id, write_epoch, write_sequence) 乐观并发水位
    let embedded_seq = store
        .entries
        .get(&storage_key)
        .and_then(|val| val.get("writeSequence"))
        .and_then(serde_json::Value::as_u64)
        .filter(|&seq| seq > 0);
    let stored_seq = match (
        store
            .write_sequences
            .get(&storage_key)
            .copied()
            .filter(|&seq| seq > 0),
        embedded_seq,
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let embedded_epoch = store
        .entries
        .get(&storage_key)
        .and_then(|val| val.get("writeEpoch"))
        .and_then(serde_json::Value::as_u64)
        .filter(|&ep| ep > 0);
    let stored_epoch = match (
        store
            .write_epochs
            .get(&storage_key)
            .copied()
            .filter(|&ep| ep > 0),
        embedded_epoch,
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let embedded_writer = store
        .entries
        .get(&storage_key)
        .and_then(|val| val.get("writerId"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let stored_writer = store
        .writer_ids
        .get(&storage_key)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or(embedded_writer);

    let has_versioned_record =
        stored_seq.is_some() || stored_epoch.is_some() || stored_writer.is_some();
    let has_stored_record = store.entries.contains_key(&storage_key) || has_versioned_record;
    let has_incoming_baseline = expected_base_writer.is_some()
        || expected_base_epoch.is_some()
        || expected_base_seq.is_some();

    let incoming_writer = layout.writer_id.as_deref();
    let incoming_epoch = layout.write_epoch;
    let incoming_seq = layout.write_sequence;

    let make_stale_details = |reason: &str| {
        serde_json::json!({
            "reason": reason,
            "storageKey": storage_key,
            "existingWriteSequence": stored_seq,
            "incomingWriteSequence": incoming_seq,
            "existingWriterId": stored_writer,
            "incomingWriterId": incoming_writer,
            "existingWriteEpoch": stored_epoch,
            "incomingWriteEpoch": incoming_epoch,
            "expectedBaseWriterId": expected_base_writer.as_deref(),
            "expectedBaseEpoch": expected_base_epoch,
            "expectedBaseSequence": expected_base_seq,
        })
    };

    if has_stored_record {
        let stored_seq_val = stored_seq.unwrap_or(0);
        let stored_epoch_val = stored_epoch.unwrap_or(0);

        // P1-07：已有受追踪写入方或代次水位（含完整 `(writerId, writeEpoch, writeSequence)` 记录）时，
        // 严禁缺少 `writerId` 或 `writeEpoch` 的不完整写入绕过归属/代次校验
        let missing_required_writer = stored_writer.is_some() && incoming_writer.is_none();
        let missing_required_epoch = stored_epoch_val > 0 && incoming_epoch.is_none();
        if missing_required_writer || missing_required_epoch {
            return Err(ipc::AppError::stale_state(
                format!(
                    "拒绝不完整布局写入覆盖已受控记录：键 '{storage_key}' 当前归属 ({stored_writer:?}, epoch={stored_epoch_val}, seq={stored_seq_val})，收到 ({incoming_writer:?}, epoch={incoming_epoch:?}, seq={incoming_seq:?})"
                ),
                None,
                None,
                None,
            )
            .with_sanitized_details(make_stale_details("stale_layout_writer")));
        }

        if stored_writer.as_deref() == incoming_writer {
            // 同一写入方（或均未携带 writerId 保持向后兼容）：要求代次不回退且序号严格递增
            if stored_epoch_val > 0 && !incoming_epoch.is_some_and(|ep| ep >= stored_epoch_val) {
                return Err(ipc::AppError::stale_state(
                    format!(
                        "拒绝落盘过期代次布局快照：键 '{storage_key}' 当前代次为 {stored_epoch_val}，收到代次 {incoming_epoch:?}"
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(make_stale_details("stale_layout_writer")));
            }
            if stored_seq_val > 0 && !incoming_seq.is_some_and(|seq| seq > stored_seq_val) {
                return Err(ipc::AppError::stale_state(
                    format!(
                        "拒绝落盘过期布局快照：键 '{storage_key}' 当前持久化序号为 {stored_seq_val}，收到序号 {incoming_seq:?}"
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(make_stale_details("stale_write_sequence")));
            }
        } else {
            // 跨窗口写入方接管：必须携带有效 writerId，且同时满足 writeEpoch 与 writeSequence 严格递增
            let can_takeover = incoming_writer.is_some()
                && incoming_epoch.is_some_and(|ep| ep > stored_epoch_val)
                && incoming_seq.is_some_and(|seq| seq > stored_seq_val);
            if !can_takeover {
                return Err(ipc::AppError::stale_state(
                    format!(
                        "拒绝过期窗口写入方覆盖布局快照：键 '{storage_key}' 当前归属 ({stored_writer:?}, epoch={stored_epoch_val}, seq={stored_seq_val})，收到 ({incoming_writer:?}, epoch={incoming_epoch:?}, seq={incoming_seq:?})"
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(make_stale_details("stale_layout_writer")));
            }
        }
    }

    // P0-10：磁盘已有版本记录（或写入者显式声明基线）时，强制执行基线版本 CAS 校验，
    // 要求写入者声明的读取基线与磁盘当前实际版本 `(writerId, writeEpoch, writeSequence)` 完全一致，
    // 防止普通 I/O 失败后未重读的旧布局凭借更高 epoch/sequence 覆盖其他窗口已落盘的新布局。
    if has_versioned_record || has_incoming_baseline {
        let base_matches = expected_base_writer.as_deref() == stored_writer.as_deref()
            && expected_base_epoch == stored_epoch
            && expected_base_seq == stored_seq;
        if !base_matches {
            return Err(ipc::AppError::stale_state(
                format!(
                    "拒绝基线版本不匹配的布局写入：键 '{storage_key}' 磁盘当前版本为 ({stored_writer:?}, epoch={stored_epoch:?}, seq={stored_seq:?})，写入者声明基线为 ({expected_base_writer:?}, epoch={expected_base_epoch:?}, seq={expected_base_seq:?})"
                ),
                None,
                None,
                None,
            )
            .with_sanitized_details(make_stale_details("stale_layout_base_version")));
        }
    }

    if let Some(incoming_seq) = layout.write_sequence {
        store
            .write_sequences
            .insert(storage_key.clone(), incoming_seq);
    }
    if let Some(incoming_epoch) = layout.write_epoch {
        store
            .write_epochs
            .insert(storage_key.clone(), incoming_epoch);
    }
    if let Some(ref writer_id) = layout.writer_id {
        store
            .writer_ids
            .insert(storage_key.clone(), writer_id.clone());
    }

    store.version = LAYOUT_STORE_SCHEMA_VERSION;
    store.entries.insert(storage_key, layout_value);

    let serialized = serde_json::to_vec_pretty(&store).map_err(|err| {
        ipc::AppError::serialization_error(format!("Failed to serialize layout store JSON: {err}"))
    })?;
    write_store(&store_path, &serialized)
}

/// 从指定应用数据目录加载 `(window_kind, repo_id)` 对应的布局快照；
/// 仅 `NotFound` 或损坏 JSON 时回退默认布局，其他 I/O 错误直接报错；
/// 单个条目归属不匹配、格式损坏或数值越界时拒绝采用并仅回退当前条目，绝不静默改写归属。
pub fn layout_load_in_dir(
    app_data_dir: &std::path::Path,
    repo_id: Option<String>,
    window_kind: ipc::WindowKind,
) -> Result<ipc::LayoutSnapshot, ipc::AppError> {
    layout_load_in_dir_with_state(app_data_dir, repo_id, window_kind, None)
}

/// 在指定 `AppState` 与应用数据目录上加载布局快照并同步记录同实例数据目录访问审计（W3A-R3-P1-12）
pub(super) fn layout_load_in_state_with_dir(
    state: &AppState,
    app_data_dir: &std::path::Path,
    repo_id: Option<String>,
    window_kind: ipc::WindowKind,
) -> Result<ipc::LayoutSnapshot, ipc::AppError> {
    layout_load_in_dir_with_state(app_data_dir, repo_id, window_kind, Some(state))
}

fn layout_load_in_dir_with_state(
    app_data_dir: &std::path::Path,
    repo_id: Option<String>,
    window_kind: ipc::WindowKind,
    state_opt: Option<&AppState>,
) -> Result<ipc::LayoutSnapshot, ipc::AppError> {
    let validated_dir = validate_layout_app_data_dir(app_data_dir)?;
    let normalized_repo_id = normalize_layout_repo_id(repo_id.as_deref());
    let storage_key = layout_storage_key(window_kind, normalized_repo_id.as_deref());

    let _guard = lock_mutex(shared_layout_store_lock());
    let store_path = validated_dir.join(LAYOUT_STORE_FILE_NAME);
    let read_outcome = match state_opt {
        Some(state) => super::layout::read_layout_store_file_with_state(&store_path, state)?,
        None => read_layout_store_file(&store_path)?,
    };
    let store = match read_outcome {
        ReadLayoutStoreOutcome::Loaded(existing) => existing,
        ReadLayoutStoreOutcome::NotFound | ReadLayoutStoreOutcome::CorruptJson => {
            return Ok(default_layout_for(normalized_repo_id, window_kind));
        }
    };

    let Some(raw_entry) = store.entries.get(&storage_key) else {
        return Ok(default_layout_for(normalized_repo_id, window_kind));
    };

    match serde_json::from_value::<ipc::LayoutSnapshot>(raw_entry.clone()) {
        Ok(mut parsed) => {
            if validate_layout_ownership(&parsed, normalized_repo_id.as_deref(), window_kind)
                .is_err()
            {
                return Ok(default_layout_for(normalized_repo_id, window_kind));
            }
            if let Some(seq) = store
                .write_sequences
                .get(&storage_key)
                .copied()
                .filter(|&seq| seq > 0 && parsed.write_sequence.is_none_or(|cur| seq > cur))
            {
                parsed.write_sequence = Some(seq);
            }
            if let Some(epoch) = store
                .write_epochs
                .get(&storage_key)
                .copied()
                .filter(|&epoch| epoch > 0 && parsed.write_epoch.is_none_or(|cur| epoch > cur))
            {
                parsed.write_epoch = Some(epoch);
            }
            if parsed.writer_id.is_none() {
                parsed.writer_id = store
                    .writer_ids
                    .get(&storage_key)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            Ok(sanitize_loaded_layout(
                parsed,
                normalized_repo_id,
                window_kind,
            ))
        }
        Err(_) => Ok(default_layout_for(normalized_repo_id, window_kind)),
    }
}
