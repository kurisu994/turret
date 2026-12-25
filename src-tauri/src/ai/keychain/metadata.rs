use super::*;

/// 固定的系统钥匙串 Service 标识
pub const KEYCHAIN_SERVICE: &str = "cn.turret.desktop.ai";

/// 非敏感密钥元数据默认文件名（持久化于应用数据目录，仅记录布尔配置态与绑定端点指纹，绝不存明文密钥）
pub const KEYCHAIN_METADATA_FILE_NAME: &str = "ai-secret-metadata.json";

/// 短期内存密钥缓存默认过期时间（5 分钟）
pub const DEFAULT_SECRET_CACHE_TTL: Duration = Duration::from_secs(300);

/// 账号与服务名规范化后的最大 UTF-8 字节长度
pub const MAX_ACCOUNT_NAME_BYTES: usize = 256;

/// 并发读写发生账号代际变化时的最大有界重试次数
pub(super) const MAX_READ_EPOCH_RETRIES: usize = 3;

/// 非敏感密钥元数据持久化文件结构版本号
pub(super) const KEYCHAIN_METADATA_SCHEMA_VERSION: u32 = 1;

static NEXT_METADATA_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_metadata_schema_version() -> u32 {
    KEYCHAIN_METADATA_SCHEMA_VERSION
}

/// 单个系统钥匙串账号的非敏感配置元数据（绝不含任何明文密钥）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretAccountMetadata {
    /// 是否已在系统钥匙串保存密钥（纯非敏感布尔态）
    pub configured: bool,
    /// 保存该密钥时绑定的权威规范化端点指纹（如 `https://api.openai.com/v1/chat/completions`）；
    /// `None` 表示未绑定特定端点（兼容旧测试或无端点保存场景）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_endpoint_fingerprint: Option<String>,
}

/// 持久化于应用数据目录的非敏感密钥元数据文件根结构（按 `service -> account` 隔离，零明文密钥）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SecretMetadataFile {
    #[serde(default = "default_metadata_schema_version")]
    pub(super) version: u32,
    #[serde(default)]
    pub(super) services: HashMap<String, HashMap<String, SecretAccountMetadata>>,
}

pub(super) enum ReadMetadataFileOutcome {
    Loaded(SecretMetadataFile),
    NotFound,
    CorruptJson,
}

/// 临时元数据文件独占清理守卫：仅在 `create_new` 成功后激活，防止失败残留临时文件
struct OwnedMetadataTempGuard {
    path: PathBuf,
    armed: bool,
}

impl OwnedMetadataTempGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedMetadataTempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 读取非敏感密钥元数据文件：
/// - D0 隔离模式下经固定目录句柄与非跟随单硬链接校验（P0-01 防逃逸）；
/// - 非隔离生产模式下 100% 沿用基线 `fs::read`（P2-01）；
///
/// 仅文件缺失或损坏 JSON 安全视为空状态，其他真实 I/O 错误直接向上报告。
pub(super) fn read_metadata_file(path: &Path) -> Result<ReadMetadataFileOutcome, AppError> {
    let bytes = match crate::desktop::expected_isolated_app_data_dir_identity_for_file(path)? {
        Some(expected_dir_identity) => {
            match platform::read_pinned_regular_file_nofollow(path, expected_dir_identity) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Ok(ReadMetadataFileOutcome::NotFound),
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "读取 AI 凭据非敏感元数据文件 '{}' 失败: {err}",
                        path.display()
                    )));
                }
            }
        }
        None => match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ReadMetadataFileOutcome::NotFound);
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "读取 AI 凭据非敏感元数据文件 '{}' 失败: {err}",
                    path.display()
                )));
            }
        },
    };

    match serde_json::from_slice::<SecretMetadataFile>(&bytes) {
        Ok(file) => Ok(ReadMetadataFileOutcome::Loaded(file)),
        Err(_) => Ok(ReadMetadataFileOutcome::CorruptJson),
    }
}

/// 原子写入非敏感密钥元数据文件（隔离模式下钉住父目录防逃逸，非隔离生产模式沿用基线建目录与原子替换）
pub(super) fn atomic_write_metadata_file(target_path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let parent = target_path
        .parent()
        .ok_or_else(|| AppError::io_error("AI 凭据元数据路径缺少父目录"))?;
    let pinned_dir =
        match crate::desktop::expected_isolated_app_data_dir_identity_for_file(target_path)? {
            Some(expected_dir_identity) => Some(
                platform::verify_pinned_regular_file_target_for_write(
                    target_path,
                    expected_dir_identity,
                )
                .map_err(|err| {
                    AppError::io_error(format!(
                        "校验 AI 凭据元数据目录 '{}' 失败: {err}",
                        parent.display()
                    ))
                })?,
            ),
            None => {
                // 非隔离生产模式：100% 沿用基线建目录与原子替换路径（P2-01）
                fs::create_dir_all(parent).map_err(|err| {
                    AppError::io_error(format!(
                        "创建 AI 凭据元数据目录 '{}' 失败: {err}",
                        parent.display()
                    ))
                })?;
                None
            }
        };

    let seq = NEXT_METADATA_TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    let tmp_path = parent.join(format!(".ai-secret-metadata.{pid}.{seq}.{nonce}.tmp"));

    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| {
            AppError::io_error(format!(
                "创建 AI 凭据元数据临时文件 '{}' 失败: {err}",
                tmp_path.display()
            ))
        })?;
    let mut tmp_guard = OwnedMetadataTempGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    file.write_all(bytes).map_err(|err| {
        AppError::io_error(format!(
            "写入 AI 凭据元数据临时文件 '{}' 失败: {err}",
            tmp_path.display()
        ))
    })?;
    file.flush().map_err(|err| {
        AppError::io_error(format!(
            "刷新 AI 凭据元数据临时文件 '{}' 失败: {err}",
            tmp_path.display()
        ))
    })?;
    file.sync_all().map_err(|err| {
        AppError::io_error(format!(
            "同步 AI 凭据元数据临时文件 '{}' 至磁盘失败: {err}",
            tmp_path.display()
        ))
    })?;
    drop(file);

    match pinned_dir {
        Some(ref pinned) => {
            platform::atomic_replace_pinned_regular_file(pinned, &tmp_path, target_path)
        }
        None => platform::atomic_replace_file(&tmp_path, target_path),
    }
    .map_err(|err| {
        AppError::io_error(format!(
            "原子替换 AI 凭据元数据文件 '{}' 失败: {err}",
            target_path.display()
        ))
    })?;
    tmp_guard.disarm();
    Ok(())
}

/// 校验并提取磁盘元数据文件中指定 `service` 下的合法非敏感账号条目（损坏或非法指纹条目安全忽略）
pub(super) fn sanitize_service_metadata_entries(
    file: &SecretMetadataFile,
    service: &str,
) -> HashMap<String, Option<String>> {
    let mut out = HashMap::new();
    let Some(accounts) = file.services.get(service) else {
        return out;
    };
    for (raw_account, meta) in accounts {
        if !meta.configured {
            continue;
        }
        let Ok(normalized_account) = normalize_account_name(raw_account) else {
            continue;
        };
        let sanitized_fp = match meta.bound_endpoint_fingerprint.as_deref() {
            Some(raw_fp) => {
                // 元数据里若记录了非法/被篡改的端点指纹，直接丢弃该条目以免绕过绑定护栏
                match normalize_endpoint_fingerprint_with_options(raw_fp, true) {
                    Ok(valid_fp) => Some(valid_fp),
                    Err(_) => continue,
                }
            }
            None => None,
        };
        out.insert(normalized_account, sanitized_fp);
    }
    out
}

/// 获取互斥锁并在毒化时平滑恢复，避免跨线程级联 panic
pub(super) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 获取读写锁的共享读守卫并在毒化时平滑恢复
pub(super) fn read_unpoisoned<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 获取读写锁的独占写守卫并在毒化时平滑恢复
pub(super) fn write_unpoisoned<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 挥发清零字节切片，防止编译器将密钥擦除优化消除
pub(super) fn zeroize_slice(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: byte 来自有效可变引用，write_volatile 防止编译器死存储消除
        unsafe {
            std::ptr::write_volatile(std::ptr::from_mut(byte), 0u8);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// 挥发清零 `Vec<u8>` 已用区间与剩余已分配容量并清空长度
pub(super) fn zeroize_bytes(buf: &mut Vec<u8>) {
    zeroize_slice(buf.as_mut_slice());
    for slot in buf.spare_capacity_mut() {
        // SAFETY: slot 指向 buf 已分配容量内的独立字节槽位
        unsafe {
            std::ptr::write_volatile(slot.as_mut_ptr(), 0u8);
        }
    }
    compiler_fence(Ordering::SeqCst);
    buf.clear();
}
