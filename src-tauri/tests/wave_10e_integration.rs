//! 波次 10E.4 端到端集成验收测试：
//! - 六种图片（PNG / JPG / SVG / WebP / GIF / ICO）纯 Rust 识别、尺寸/字节数/指纹解析与三版本双基准切换（a15）
//! - 新增/删除单侧图片、损坏图片头、超限字节（>10 MiB）、伪装扩展名回退、SVG 脚本/事件/外链/实体安全拦截（a15）
//! - 路径穿越与工作区外符号链接拒绝，且纯只读验证 `.git/index` 零改动（a15）
//! - 纯 Mode 变更（含图片仅改权限 `100644 ↔ 100755`）、纯 Rename 与混合改名+改内容/改权限分类（a16）
//! - 过期 `state_version` / `index_version` 触发 `StaleState` 守卫（a07 / a08）
//! - `repo_get_diff`、`ai_generate_commit_message`、`ai_cancel_generation` 最小必要 IPC 接线、流式帧与取消断言

mod support;

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::json;
use support::fixtures::FixtureRepo;
use support::sse::{DisconnectReason, MockSseServer, SseScript};
use turret_lib::ai::client::{normalize_endpoint_fingerprint, AiClientConfig};
use turret_lib::ai::context::AiContextOptions;
use turret_lib::ai::keychain::{
    KeychainBackend, KeychainBackendError, KeychainManager, SecretString, DEFAULT_SECRET_CACHE_TTL,
    KEYCHAIN_METADATA_FILE_NAME,
};
use turret_lib::env_fix::EnvFixState;
use turret_lib::git::reader::{
    encode_repo_path_bytes, read_file_diff, release_image_preview_handle,
    release_image_previews_for_repo, resolve_image_preview_handle, MAX_IMAGE_DECODE_DIMENSION,
    MAX_IMAGE_PREVIEW_BYTES,
};
use turret_lib::ipc::{
    sanitize_diagnostic, AiCommitMode, AiGenerateCommitRequest, AppError, AppErrorCode,
    CommitRequest, DiffBasis, DiffKind, DiffRequest, DiffResponse, DiffTruncatedReason,
    IpcStreamFrame,
};
use turret_lib::platform::{
    current_platform, set_executable_permissions, ExclusiveTempDir, PlatformTarget,
};
use turret_lib::repo_manager::RepoManager;
use turret_lib::{
    active_ai_generation_count, active_operation_count, cancel_ai_generation_with_status,
    clear_ai_runtime_config, commands, dispatch_ipc_smoke, get_active_ai_config_version,
    get_configured_ai_runtime_config, get_confirmed_ai_config_version,
    handle_ai_secret_set_with_keychain, handle_ai_secret_status_with_keychain,
    is_ai_runtime_configured, set_ai_runtime_config, shared_ai_session_registry, AiCancelStatus,
    AiRuntimeConfig,
};

/// 构造单线程 Tokio 运行时（Cargo.toml 锁定未启用 tokio macros 特性）
fn build_current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

/// 构造多线程 Tokio 运行时（供流式生成与并发取消验收使用）
fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

/// 在夹具仓库中执行 Git 命令并断言成功
fn run_fixture_git_ok(repo: &FixtureRepo, args: &[&str]) -> Output {
    let output = repo
        .git_command(args)
        .output()
        .expect("execute fixture git command");
    assert!(
        output.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// 进程级全局 `RepoManager` 清理守卫，防止测试异常中断造成共享仓库句柄残留
struct SharedRepoGuard {
    repo_id: String,
    active: bool,
}

impl SharedRepoGuard {
    fn new(repo_id: String) -> Self {
        Self {
            repo_id,
            active: true,
        }
    }

    async fn close_async(mut self) -> bool {
        self.active = false;
        commands::repo_close(self.repo_id.clone())
            .await
            .expect("commands::repo_close should succeed")
    }
}

impl Drop for SharedRepoGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = RepoManager::shared().close_repo(&self.repo_id);
        }
    }
}

/// 离线内存密钥后端，供 AI IPC 集成测试隔离系统钥匙串并统计底层 `get_secret` 调用次数
struct MemoryKeychainBackend {
    entries: Mutex<HashMap<(String, String), SecretString>>,
    get_calls: AtomicUsize,
}

impl MemoryKeychainBackend {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            get_calls: AtomicUsize::new(0),
        }
    }

    fn get_calls(&self) -> usize {
        self.get_calls.load(Ordering::SeqCst)
    }
}

impl KeychainBackend for MemoryKeychainBackend {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert((service.to_string(), account.to_string()), secret.clone());
        Ok(())
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        self.get_calls.fetch_add(1, Ordering::SeqCst);
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&(service.to_string(), account.to_string()))
            .cloned()
            .ok_or(KeychainBackendError::NotFound)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .remove(&(service.to_string(), account.to_string()))
            .is_some()
        {
            Ok(())
        } else {
            Err(KeychainBackendError::NotFound)
        }
    }
}

/// 计算 PNG chunk 的 IEEE CRC32 校验和
fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// 构造最小结构合法 PNG 字节（含完整 8 字节签名、IHDR 宽高、有效非空 IDAT 与 IEND 尾块）
fn make_valid_png_header(width: u32, height: u32) -> Vec<u8> {
    if width <= 64 && height <= 64 {
        return support::fixtures::make_minimal_png(width, height, [0x20, 0x60, 0xd0, 0xff]);
    }
    let mut bytes = Vec::with_capacity(68);
    bytes.extend_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(17);
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    // bit_depth=8, color_type=6 (RGBA), compression=0, filter=0, interlace=0
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(&ihdr);
    bytes.extend_from_slice(&png_crc32(&ihdr).to_be_bytes());

    // 大尺寸样本写入非空合法 zlib 载荷 IDAT（避免为 20000x20000 解码炸弹分配巨额像素内存，同时满足非空 IDAT 要求）
    let minimal_zlib: [u8; 11] = [
        0x78, 0x01, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01,
    ];
    let mut idat = Vec::with_capacity(4 + minimal_zlib.len());
    idat.extend_from_slice(b"IDAT");
    idat.extend_from_slice(&minimal_zlib);
    bytes.extend_from_slice(&(minimal_zlib.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&idat);
    bytes.extend_from_slice(&png_crc32(&idat).to_be_bytes());

    bytes.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
    bytes
}

/// 构造最小结构合法 Baseline JPEG（含 SOI、SOF0 宽高与 EOI）
fn make_minimal_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(20);
    bytes.extend_from_slice(&[0xFF, 0xD8]);
    bytes.extend_from_slice(&[0xFF, 0xC0]);
    bytes.extend_from_slice(&11u16.to_be_bytes());
    bytes.push(8);
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.push(1);
    bytes.extend_from_slice(&[1, 0x11, 0]);
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    bytes
}

/// 构造最小结构合法 WebP 有损 `VP8 ` 关键帧样本
fn make_vp8_lossy_webp(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(30);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&22u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBP");
    bytes.extend_from_slice(b"VP8 ");
    bytes.extend_from_slice(&10u32.to_le_bytes());
    bytes.extend_from_slice(&[0x10, 0x00, 0x00, 0x9D, 0x01, 0x2A]);
    bytes.extend_from_slice(&(width & 0x3FFF).to_le_bytes());
    bytes.extend_from_slice(&(height & 0x3FFF).to_le_bytes());
    bytes
}

/// 构造最小结构合法 WebP 扩展 `VP8X` 样本（24-bit 宽高减一编码）
fn make_vp8x_webp(width: u32, height: u32) -> Vec<u8> {
    let wm1 = width.saturating_sub(1);
    let hm1 = height.saturating_sub(1);
    let mut bytes = Vec::with_capacity(30);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&22u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBP");
    bytes.extend_from_slice(b"VP8X");
    bytes.extend_from_slice(&10u32.to_le_bytes());
    bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    bytes.push((wm1 & 0xFF) as u8);
    bytes.push(((wm1 >> 8) & 0xFF) as u8);
    bytes.push(((wm1 >> 16) & 0xFF) as u8);
    bytes.push((hm1 & 0xFF) as u8);
    bytes.push(((hm1 >> 8) & 0xFF) as u8);
    bytes.push(((hm1 >> 16) & 0xFF) as u8);
    bytes
}

/// 构造最小结构合法 `GIF87a` 样本
fn make_gif87a(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(14);
    bytes.extend_from_slice(b"GIF87a");
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x3B]);
    bytes
}

/// 构造多条目 ICO（支持原始宽高字节 `0` 表示 256px）
fn make_ico_with_raw_dims(entries: &[(u8, u8)]) -> Vec<u8> {
    let count = u16::try_from(entries.len()).expect("ico entry count fits u16");
    let header_end = 6usize + entries.len() * 16;
    let mut payloads: Vec<Vec<u8>> = Vec::with_capacity(entries.len());
    for &(raw_w, raw_h) in entries {
        let w = if raw_w == 0 { 256 } else { u32::from(raw_w) };
        let h = if raw_h == 0 { 256 } else { u32::from(raw_h) };
        payloads.push(make_valid_png_header(w, h));
    }

    let mut out = Vec::new();
    out.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
    out.extend_from_slice(&count.to_le_bytes());

    let mut cur_offset = header_end as u32;
    for (&(raw_w, raw_h), payload) in entries.iter().zip(payloads.iter()) {
        let payload_len = u32::try_from(payload.len()).expect("ico payload fits u32");
        out.push(raw_w);
        out.push(raw_h);
        out.push(0);
        out.push(0);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&cur_offset.to_le_bytes());
        cur_offset = cur_offset.saturating_add(payload_len);
    }

    for payload in payloads {
        out.extend_from_slice(&payload);
    }
    out
}

/// 构造基础 `DiffRequest` 快捷函数
fn build_diff_req(
    repo_id: &str,
    repo_path: &str,
    basis: DiffBasis,
    state_version: u64,
    index_version: u64,
    request_id: &str,
) -> DiffRequest {
    DiffRequest {
        repo_id: repo_id.to_string(),
        repo_path: repo_path.to_string(),
        basis,
        ignore_whitespace: false,
        state_version,
        index_version,
        request_id: Some(request_id.to_string()),
        hunk_index: None,
        chunk_index: None,
        commit_oid: None,
        parent_oid: None,
    }
}

/// 读取 `<repo>/.git/index` 原始字节快照（验证纯只读绝不修改 Index）
fn read_git_index_bytes(repo: &FixtureRepo) -> Vec<u8> {
    fs::read(repo.path().join(".git").join("index")).expect("read .git/index bytes")
}

/// 通过 `git cat-file blob` 读取 HEAD 或 Index 指定路径的原始字节用于比对预览载荷
fn read_git_spec_bytes(repo: &FixtureRepo, spec: &str) -> Vec<u8> {
    run_fixture_git_ok(repo, &["cat-file", "blob", spec]).stdout
}

/// 构造 OpenAI 兼容 SSE data 帧文本
fn make_openai_sse_chunk(content: &str) -> String {
    let payload = json!({
        "id": "chatcmpl-10e4",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "content": content },
            "finish_reason": serde_json::Value::Null
        }]
    });
    format!("data: {payload}\n\n")
}

#[test]
fn wave_10e_six_image_formats_and_dual_basis_metadata_and_handles() {
    let repo = FixtureRepo::media_and_metadata(2026_1001);
    let index_before = read_git_index_bytes(&repo);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open media_and_metadata repo");

        struct ExpectedImageSpec {
            path: &'static str,
            format: &'static str,
            mime: &'static str,
            head_dims: (u32, u32),
            index_dims: (u32, u32),
            worktree_dims: (u32, u32),
        }

        let specs = [
            ExpectedImageSpec {
                path: "assets/sample.png",
                format: "png",
                mime: "image/png",
                head_dims: (2, 2),
                index_dims: (4, 3),
                worktree_dims: (6, 5),
            },
            ExpectedImageSpec {
                path: "assets/sample.jpg",
                format: "jpeg",
                mime: "image/jpeg",
                head_dims: (6, 5),
                index_dims: (12, 10),
                worktree_dims: (20, 18),
            },
            ExpectedImageSpec {
                path: "assets/sample.svg",
                format: "svg",
                mime: "image/svg+xml",
                head_dims: (16, 16),
                index_dims: (24, 20),
                worktree_dims: (32, 28),
            },
            ExpectedImageSpec {
                path: "assets/sample.webp",
                format: "webp",
                mime: "image/webp",
                head_dims: (4, 4),
                index_dims: (8, 6),
                worktree_dims: (16, 12),
            },
            ExpectedImageSpec {
                path: "assets/sample.gif",
                format: "gif",
                mime: "image/gif",
                head_dims: (2, 2),
                index_dims: (5, 4),
                worktree_dims: (9, 7),
            },
            ExpectedImageSpec {
                path: "assets/sample.ico",
                format: "ico",
                mime: "image/x-icon",
                head_dims: (16, 16),
                index_dims: (32, 32),
                worktree_dims: (32, 32),
            },
        ];

        let mut last_valid_handle = String::new();

        for spec in specs {
            let head_raw = read_git_spec_bytes(&repo, &format!("HEAD:{}", spec.path));
            let index_raw = read_git_spec_bytes(&repo, &format!(":{}", spec.path));
            let wt_raw = fs::read(repo.path().join(spec.path)).expect("read worktree image");

            let staged = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    spec.path,
                    DiffBasis::Staged,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-staged-{}", spec.format),
                ),
            )
            .await
            .expect("read staged image diff");

            assert_eq!(staged.kind, DiffKind::Image, "staged {}", spec.path);
            assert_eq!(staged.hunk_count, 0);
            assert!(staged.lines.is_empty());
            assert!(!staged.summary_only);
            assert!(staged.truncated_reasons.is_empty());

            let staged_img = staged
                .image_diff
                .as_ref()
                .expect("staged image_diff must be Some");
            let s_old = staged_img
                .old_side
                .as_ref()
                .expect("staged old_side must exist");
            let s_new = staged_img
                .new_side
                .as_ref()
                .expect("staged new_side must exist");

            assert_eq!(s_old.format, spec.format);
            assert_eq!((s_old.width, s_old.height), spec.head_dims);
            assert_eq!(s_old.byte_size, head_raw.len() as u64);
            assert!(s_old.fingerprint.starts_with("sha256:"));

            assert_eq!(s_new.format, spec.format);
            assert_eq!((s_new.width, s_new.height), spec.index_dims);
            assert_eq!(s_new.byte_size, index_raw.len() as u64);
            assert!(s_new.fingerprint.starts_with("sha256:"));
            assert_ne!(s_old.fingerprint, s_new.fingerprint);

            let s_old_handle = s_old
                .preview_handle
                .as_deref()
                .expect("staged old preview_handle");
            let s_new_handle = s_new
                .preview_handle
                .as_deref()
                .expect("staged new preview_handle");
            assert!(s_old_handle.starts_with("preview://"));
            assert!(s_new_handle.starts_with("preview://"));

            let resolved_head = resolve_image_preview_handle(
                s_old_handle,
                &snap.repo_id,
                snap.state_version,
                snap.index_version,
            )
            .expect("resolve HEAD preview handle");
            assert_eq!(resolved_head.mime_type, spec.mime);
            assert_eq!(resolved_head.bytes, head_raw);
            assert_eq!((resolved_head.width, resolved_head.height), spec.head_dims);

            let resolved_index = resolve_image_preview_handle(
                s_new_handle,
                &snap.repo_id,
                snap.state_version,
                snap.index_version,
            )
            .expect("resolve Index preview handle");
            assert_eq!(resolved_index.mime_type, spec.mime);
            assert_eq!(resolved_index.bytes, index_raw);
            assert_eq!(
                (resolved_index.width, resolved_index.height),
                spec.index_dims
            );

            let unstaged = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    spec.path,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-unstaged-{}", spec.format),
                ),
            )
            .await
            .expect("read unstaged image diff");

            assert_eq!(unstaged.kind, DiffKind::Image, "unstaged {}", spec.path);
            let unstaged_img = unstaged
                .image_diff
                .as_ref()
                .expect("unstaged image_diff must be Some");
            let u_old = unstaged_img
                .old_side
                .as_ref()
                .expect("unstaged old_side must exist");
            let u_new = unstaged_img
                .new_side
                .as_ref()
                .expect("unstaged new_side must exist");

            // 三版本基准无缝衔接：Staged 新侧（Index）与 Unstaged 旧侧（Index）指纹和体积完全一致
            assert_eq!(u_old.fingerprint, s_new.fingerprint);
            assert_eq!(u_old.byte_size, s_new.byte_size);
            assert_eq!((u_old.width, u_old.height), spec.index_dims);

            assert_eq!(u_new.format, spec.format);
            assert_eq!((u_new.width, u_new.height), spec.worktree_dims);
            assert_eq!(u_new.byte_size, wt_raw.len() as u64);
            assert_ne!(u_new.fingerprint, u_old.fingerprint);
            assert_ne!(u_new.fingerprint, s_old.fingerprint);

            let u_new_handle = u_new
                .preview_handle
                .as_deref()
                .expect("unstaged new preview_handle");
            let resolved_wt = resolve_image_preview_handle(
                u_new_handle,
                &snap.repo_id,
                snap.state_version,
                snap.index_version,
            )
            .expect("resolve Worktree preview handle");
            assert_eq!(resolved_wt.bytes, wt_raw);
            assert_eq!(resolved_wt.mime_type, spec.mime);
            last_valid_handle = u_new_handle.to_string();
        }

        // 畸形句柄返回 InvalidInput；过期版本与显式释放后返回 StaleState
        let bad_err = resolve_image_preview_handle(
            "file:///etc/passwd",
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect_err("non-preview scheme must be rejected");
        assert_eq!(bad_err.code, AppErrorCode::InvalidInput);

        let mismatch_err = resolve_image_preview_handle(
            &last_valid_handle,
            &snap.repo_id,
            snap.state_version + 1,
            snap.index_version,
        )
        .expect_err("mismatched state_version must return StaleState");
        assert_eq!(mismatch_err.code, AppErrorCode::StaleState);

        assert!(release_image_preview_handle(&last_valid_handle));
        let released_err = resolve_image_preview_handle(
            &last_valid_handle,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect_err("released preview handle must return StaleState");
        assert_eq!(released_err.code, AppErrorCode::StaleState);

        let cleaned = release_image_previews_for_repo(&snap.repo_id);
        assert!(cleaned > 0);
    });

    assert_eq!(
        read_git_index_bytes(&repo),
        index_before,
        "readonly image diff must never mutate .git/index"
    );
}

#[test]
fn wave_10e_extra_format_variants_ico_256_webp_vp8_vp8x_gif87a_svg_viewbox() {
    let repo = FixtureRepo::normal_repo(2026_1002);

    // ICO 0x0 规范表示 256x256（含 16x16 + 0x0 双条目，应选最大像素面积 256x256）
    repo.try_write_repo_file(
        "media/icon_256.ico",
        &make_ico_with_raw_dims(&[(16, 16), (0, 0)]),
    )
    .expect("write icon_256.ico");
    // WebP VP8 有损关键帧
    repo.try_write_repo_file("media/lossy.webp", &make_vp8_lossy_webp(320, 240))
        .expect("write lossy.webp");
    // WebP VP8X 扩展头
    repo.try_write_repo_file("media/extended.webp", &make_vp8x_webp(1024, 768))
        .expect("write extended.webp");
    // GIF87a
    repo.try_write_repo_file("media/classic.gif", &make_gif87a(18, 14))
        .expect("write classic.gif");
    // SVG 仅 viewBox 与单边按 viewBox 比例缩放
    repo.try_write_repo_file(
        "media/viewbox_only.svg",
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 80"><rect width="120" height="80" fill="#0ea5e9"/></svg>"##,
    )
    .expect("write viewbox_only.svg");
    repo.try_write_repo_file(
        "media/width_scaled.svg",
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="60px" viewBox="0 0 120 80"><rect width="120" height="80" fill="#10b981"/></svg>"##,
    )
    .expect("write width_scaled.svg");
    // 大写 .JPEG 扩展名识别
    repo.try_write_repo_file("media/UPPER.JPEG", &make_minimal_jpeg(48, 36))
        .expect("write UPPER.JPEG");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open extra variants repo");

        let cases = [
            ("media/icon_256.ico", "ico", 256u32, 256u32),
            ("media/lossy.webp", "webp", 320, 240),
            ("media/extended.webp", "webp", 1024, 768),
            ("media/classic.gif", "gif", 18, 14),
            ("media/viewbox_only.svg", "svg", 120, 80),
            ("media/width_scaled.svg", "svg", 60, 40),
            ("media/UPPER.JPEG", "jpeg", 48, 36),
        ];

        for (path, expected_fmt, exp_w, exp_h) in cases {
            let diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    path,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-{path}"),
                ),
            )
            .await
            .expect("read extra variant image diff");

            assert_eq!(diff.kind, DiffKind::Image, "path {path}");
            let img = diff.image_diff.as_ref().expect("image_diff present");
            assert!(img.old_side.is_none(), "untracked {path} has no old_side");
            let side = img.new_side.as_ref().expect("new_side present");
            assert_eq!(side.format, expected_fmt, "format for {path}");
            assert_eq!((side.width, side.height), (exp_w, exp_h), "dims for {path}");
            assert!(
                side.preview_handle.is_some(),
                "valid {path} must get preview_handle"
            );
        }

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

#[test]
fn wave_10e_image_added_and_deleted_sides() {
    let repo = FixtureRepo::normal_repo(2026_1003);

    // 先提交两张待删除图片
    repo.try_write_repo_file("assets/staged_del.png", &make_valid_png_header(10, 12))
        .expect("write staged_del.png");
    repo.try_write_repo_file("assets/worktree_del.gif", &make_gif87a(14, 16))
        .expect("write worktree_del.gif");
    run_fixture_git_ok(
        &repo,
        &["add", "assets/staged_del.png", "assets/worktree_del.gif"],
    );
    run_fixture_git_ok(
        &repo,
        &["commit", "-m", "chore: seed images for delete tests"],
    );

    // 1. 已暂存删除（缺新侧）
    run_fixture_git_ok(&repo, &["rm", "assets/staged_del.png"]);
    // 2. 工作区删除（缺新侧）
    fs::remove_file(repo.path().join("assets/worktree_del.gif")).expect("delete worktree_del.gif");
    // 3. 已暂存新增（缺旧侧）
    repo.try_write_repo_file("assets/staged_add.png", &make_valid_png_header(22, 18))
        .expect("write staged_add.png");
    run_fixture_git_ok(&repo, &["add", "assets/staged_add.png"]);
    // 4. 工作区未跟踪新增（缺旧侧）
    repo.try_write_repo_file("assets/untracked_add.jpg", &make_minimal_jpeg(30, 24))
        .expect("write untracked_add.jpg");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open added/deleted image repo");

        // Staged Added -> old_side None, new_side Some(22x18)
        let staged_add = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/staged_add.png",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-staged-add",
            ),
        )
        .await
        .expect("staged added image");
        assert_eq!(staged_add.kind, DiffKind::Image);
        let sa_meta = staged_add.image_diff.as_ref().expect("image_diff");
        assert!(sa_meta.old_side.is_none());
        let sa_new = sa_meta.new_side.as_ref().expect("new_side");
        assert_eq!((sa_new.width, sa_new.height), (22, 18));
        assert!(sa_new.preview_handle.is_some());

        // Unstaged Untracked Added -> old_side None, new_side Some(30x24)
        let wt_add = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/untracked_add.jpg",
                DiffBasis::Unstaged,
                snap.state_version,
                snap.index_version,
                "req-wt-add",
            ),
        )
        .await
        .expect("untracked added image");
        assert_eq!(wt_add.kind, DiffKind::Image);
        let wa_meta = wt_add.image_diff.as_ref().expect("image_diff");
        assert!(wa_meta.old_side.is_none());
        let wa_new = wa_meta.new_side.as_ref().expect("new_side");
        assert_eq!((wa_new.width, wa_new.height), (30, 24));
        assert!(wa_new.preview_handle.is_some());

        // Staged Deleted -> old_side Some(10x12), new_side None
        let staged_del = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/staged_del.png",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-staged-del",
            ),
        )
        .await
        .expect("staged deleted image");
        assert_eq!(staged_del.kind, DiffKind::Image);
        let sd_meta = staged_del.image_diff.as_ref().expect("image_diff");
        assert!(sd_meta.new_side.is_none());
        let sd_old = sd_meta.old_side.as_ref().expect("old_side");
        assert_eq!((sd_old.width, sd_old.height), (10, 12));
        assert!(sd_old.preview_handle.is_some());

        // Unstaged Worktree Deleted -> old_side Some(14x16), new_side None
        let wt_del = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/worktree_del.gif",
                DiffBasis::Unstaged,
                snap.state_version,
                snap.index_version,
                "req-wt-del",
            ),
        )
        .await
        .expect("worktree deleted image");
        assert_eq!(wt_del.kind, DiffKind::Image);
        let wd_meta = wt_del.image_diff.as_ref().expect("image_diff");
        assert!(wd_meta.new_side.is_none());
        let wd_old = wd_meta.old_side.as_ref().expect("old_side");
        assert_eq!((wd_old.width, wd_old.height), (14, 16));
        assert!(wd_old.preview_handle.is_some());

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

#[test]
fn wave_10e_image_corrupted_oversized_and_disguised_extensions() {
    let repo = FixtureRepo::normal_repo(2026_1004);

    // 1. 损坏图片头（具备合法魔数但头部字段损坏或截断）
    let mut broken_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    broken_png.extend_from_slice(b"BAD_IHDR_TRUNC");
    let broken_webp: &[u8] = b"RIFF\x10\x00\x00\x00WEBPVP8 \x04\x00\x00\x00XXXX";
    let broken_svg: &[u8] = b"<svg width=\"12\" height=\"12\"><rect/>";
    repo.try_write_repo_file("bad/broken.png", &broken_png)
        .expect("write broken.png");
    repo.try_write_repo_file("bad/broken.jpg", &[0xFF, 0xD8, 0xFF, 0xD9])
        .expect("write broken.jpg");
    repo.try_write_repo_file("bad/broken.webp", broken_webp)
        .expect("write broken.webp");
    repo.try_write_repo_file(
        "bad/broken.gif",
        &[b'G', b'I', b'F', b'8', b'9', b'a', 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("write broken.gif");
    repo.try_write_repo_file("bad/broken.ico", &[0x00, 0x00, 0x01, 0x00, 0x00, 0x00])
        .expect("write broken.ico");
    repo.try_write_repo_file("bad/broken.svg", broken_svg)
        .expect("write broken.svg");

    // 2. 超限字节图片（>10 MiB：精确 MAX_IMAGE_PREVIEW_BYTES + 1024）
    let oversized_len = (MAX_IMAGE_PREVIEW_BYTES as usize) + 1024;
    let mut oversized_png = make_valid_png_header(64, 48);
    oversized_png.resize(oversized_len, 0x5A);
    repo.try_write_repo_file("big/oversized_wt.png", &oversized_png)
        .expect("write oversized_wt.png");
    repo.try_write_repo_file("big/oversized_staged.png", &oversized_png)
        .expect("write oversized_staged.png");
    run_fixture_git_ok(&repo, &["add", "big/oversized_staged.png"]);

    // 3. 伪装扩展名（纯文本冒充 PNG/SVG、ZIP 冒充 JPG、PNG 字节错用 .jpg 扩展名）
    repo.try_write_repo_file(
        "fake/fake_text.png",
        b"hello, this is plain text, not a png\n",
    )
    .expect("write fake_text.png");
    repo.try_write_repo_file(
        "fake/fake_zip.jpg",
        &[0x50, 0x4B, 0x03, 0x04, 0x00, 0x00, 0xFF],
    )
    .expect("write fake_zip.jpg");
    repo.try_write_repo_file("fake/png_named_as_jpg.jpg", &make_valid_png_header(8, 8))
        .expect("write png_named_as_jpg.jpg");
    repo.try_write_repo_file(
        "fake/not_xml.svg",
        b"plain markdown text without svg root\n",
    )
    .expect("write not_xml.svg");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open corrupted/oversized/disguised repo");

        // 损坏头：不崩溃、DiffKind::Image、preview_handle=None、width/height=0、保留 byte_size 与指纹、输出诊断
        let broken_cases = [
            ("bad/broken.png", broken_png.len() as u64),
            ("bad/broken.jpg", 4),
            ("bad/broken.webp", broken_webp.len() as u64),
            ("bad/broken.gif", 13),
            ("bad/broken.ico", 6),
            ("bad/broken.svg", broken_svg.len() as u64),
        ];
        for (path, expected_bytes) in broken_cases {
            let diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    path,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-{path}"),
                ),
            )
            .await
            .expect("corrupted image must not panic or error");

            assert_eq!(diff.kind, DiffKind::Image, "corrupted {path}");
            assert!(
                diff.content_text.is_some(),
                "corrupted {path} must provide diagnostic"
            );
            let side = diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("corrupted new_side metadata");
            assert!(
                side.preview_handle.is_none(),
                "corrupted {path} must disable preview_handle"
            );
            assert_eq!((side.width, side.height), (0, 0));
            assert_eq!(side.byte_size, expected_bytes);
            assert!(side.fingerprint.starts_with("sha256:"));
        }

        // 超限字节（Unstaged 工作区与 Staged Git blob 两侧均覆盖）
        for (path, basis) in [
            ("big/oversized_wt.png", DiffBasis::Unstaged),
            ("big/oversized_staged.png", DiffBasis::Staged),
        ] {
            let diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    path,
                    basis,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-{path}"),
                ),
            )
            .await
            .expect("oversized image must return bounded summary");

            assert_eq!(diff.kind, DiffKind::Image, "oversized {path}");
            assert!(diff.summary_only, "oversized {path} must set summary_only");
            assert_eq!(diff.truncated_reasons, vec![DiffTruncatedReason::MaxBytes]);
            assert!(diff.content_text.is_some());
            let side = diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("oversized side metadata");
            assert!(side.preview_handle.is_none());
            assert_eq!((side.width, side.height), (64, 48));
            assert_eq!(side.byte_size, oversized_len as u64);
            assert!(side.fingerprint.starts_with("sha256:"));
        }

        // 伪装扩展名：不得误判为 DiffKind::Image，按真实内容回退 Text / Binary
        let fake_cases = [
            ("fake/fake_text.png", DiffKind::Text),
            ("fake/fake_zip.jpg", DiffKind::Binary),
            ("fake/png_named_as_jpg.jpg", DiffKind::Binary),
            ("fake/not_xml.svg", DiffKind::Text),
        ];
        for (path, expected_kind) in fake_cases {
            let diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    path,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-{path}"),
                ),
            )
            .await
            .expect("disguised file diff must succeed");

            assert_eq!(diff.kind, expected_kind, "disguised {path}");
            assert!(
                diff.image_diff.is_none(),
                "disguised {path} must not emit image_diff"
            );
        }

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

#[test]
fn wave_10e_svg_security_policy_blocks_scripts_events_external_urls_and_entities() {
    let repo = FixtureRepo::normal_repo(2026_1005);

    let unsafe_svgs: [(&str, &str); 7] = [
        (
            "svg/script_tag.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><script>alert(1)</script><rect width="32" height="24"/></svg>"##,
        ),
        (
            "svg/event_attr.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><rect width="32" height="24" onclick="alert(1)"/></svg>"##,
        ),
        (
            "svg/javascript_entity.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><a href="java&#x73;cript:alert(1)"><rect width="32" height="24"/></a></svg>"##,
        ),
        (
            "svg/external_xlink.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="32" height="24"><image xlink:href="https://evil.example/pixel.png" width="32" height="24"/></svg>"##,
        ),
        (
            "svg/protocol_relative.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><image href="//evil.example/track.svg" width="32" height="24"/></svg>"##,
        ),
        (
            "svg/css_external_url.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><style>@import url("http://evil.example/x.css");</style><rect width="32" height="24" style="fill:url(https://evil.example/bg.png)"/></svg>"##,
        ),
        (
            "svg/xxe_entity.svg",
            r##"<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><text>&xxe;</text></svg>"##,
        ),
    ];

    for (path, body) in unsafe_svgs {
        repo.try_write_repo_file(path, body.as_bytes())
            .expect("write unsafe svg sample");
    }
    // 将其中一份恶意 SVG 暂存，验证 Staged 通道同样严格拦截
    run_fixture_git_ok(&repo, &["add", "svg/script_tag.svg"]);

    // 对照组：含标准 W3C xmlns 与内部 #id 引用的安全 SVG 必须允许安全预览
    let safe_svg = concat!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="40" height="30" viewBox="0 0 40 30">"##,
        r##"<defs><linearGradient id="g1"><stop offset="0%" stop-color="#2563eb"/><stop offset="100%" stop-color="#38bdf8"/></linearGradient></defs>"##,
        r##"<rect id="box" width="40" height="30" fill="url(#g1)"/><use xlink:href="#box"/></svg>"##,
    );
    repo.try_write_repo_file("svg/safe_internal.svg", safe_svg.as_bytes())
        .expect("write safe_internal.svg");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open svg security repo");

        for (path, body) in unsafe_svgs {
            let basis = if path == "svg/script_tag.svg" {
                DiffBasis::Staged
            } else {
                DiffBasis::Unstaged
            };
            let diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    path,
                    basis,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-{path}"),
                ),
            )
            .await
            .expect("unsafe svg must return safe diagnostic image diff");

            assert_eq!(diff.kind, DiffKind::Image, "unsafe {path}");
            let diag = diff
                .content_text
                .as_deref()
                .expect("unsafe svg must include diagnostic reason");
            assert!(
                diag.contains("security policy"),
                "unexpected diagnostic for {path}: {diag}"
            );

            let side = diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("unsafe svg side metadata");
            assert!(
                side.preview_handle.is_none(),
                "unsafe {path} must block preview_handle"
            );
            assert_eq!((side.width, side.height), (32, 24), "dims for {path}");
            assert_eq!(side.byte_size, body.len() as u64);
            assert!(side.fingerprint.starts_with("sha256:"));
        }

        // 安全对照组：必须签发有效 preview_handle 且精确返回原始 SVG 字节
        let safe_diff = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "svg/safe_internal.svg",
                DiffBasis::Unstaged,
                snap.state_version,
                snap.index_version,
                "req-safe-svg",
            ),
        )
        .await
        .expect("safe svg diff");
        assert_eq!(safe_diff.kind, DiffKind::Image);
        assert!(safe_diff.content_text.is_none());
        let safe_side = safe_diff
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .expect("safe svg side");
        assert_eq!((safe_side.width, safe_side.height), (40, 30));
        let safe_handle = safe_side
            .preview_handle
            .as_deref()
            .expect("safe svg must receive preview_handle");
        let payload = resolve_image_preview_handle(
            safe_handle,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect("resolve safe svg preview handle");
        assert_eq!(payload.bytes, safe_svg.as_bytes());
        assert_eq!(payload.mime_type, "image/svg+xml");

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

#[test]
fn wave_10e_path_traversal_and_escaping_symlink_rejected_readonly() {
    let repo = FixtureRepo::normal_repo(2026_1006);
    let outside_dir = ExclusiveTempDir::new("turret-10e-outside").expect("create outside dir");
    let secret_png_path = outside_dir.path().join("secret.png");
    fs::write(&secret_png_path, make_valid_png_header(16, 16)).expect("write outside secret.png");

    // 在 POSIX 平台通过运行时平台分支创建指向工作区外的真实符号链接（零平台条件编译属性）
    let created_symlinks = if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        let link_file = repo.path().join("escape_file.png");
        let link_dir = repo.path().join("escape_dir");
        let dangling_link = repo.path().join("dangling_escape.png");
        let s1 = Command::new("ln")
            .arg("-s")
            .arg(&secret_png_path)
            .arg(&link_file)
            .status()
            .expect("spawn ln -s file");
        let s2 = Command::new("ln")
            .arg("-s")
            .arg(outside_dir.path())
            .arg(&link_dir)
            .status()
            .expect("spawn ln -s dir");
        let s3 = Command::new("ln")
            .arg("-s")
            .arg("../../definitely_outside_target.png")
            .arg(&dangling_link)
            .status()
            .expect("spawn ln -s dangling");
        assert!(s1.success() && s2.success() && s3.success());
        true
    } else {
        false
    };

    let index_before = read_git_index_bytes(&repo);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open symlink/traversal repo");

        let invalid_paths = [
            "",
            "../outside.png",
            "sub/../../outside.png",
            "/etc/passwd",
            r"C:\Windows\system.ini",
            ".git/config",
        ];

        for bad_path in invalid_paths {
            let err = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    bad_path,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    "req-bad-path",
                ),
            )
            .await
            .expect_err("invalid or traversal path must return InvalidInput");
            assert_eq!(err.code, AppErrorCode::InvalidInput, "path: {bad_path}");
        }

        if created_symlinks {
            for sym_path in [
                "escape_file.png",
                "escape_dir/secret.png",
                "dangling_escape.png",
            ] {
                let err = read_file_diff(
                    &handle,
                    build_diff_req(
                        &snap.repo_id,
                        sym_path,
                        DiffBasis::Unstaged,
                        snap.state_version,
                        snap.index_version,
                        "req-symlink-escape",
                    ),
                )
                .await
                .expect_err("symlink pointing outside worktree must be rejected");
                assert_eq!(err.code, AppErrorCode::InvalidInput, "symlink: {sym_path}");
            }
        }
    });

    assert_eq!(
        read_git_index_bytes(&repo),
        index_before,
        "rejecting invalid/symlink paths must never touch .git/index"
    );
}

#[test]
fn wave_10e_metadata_mode_only_rename_only_and_mixed_changes() {
    let repo = FixtureRepo::media_and_metadata(2026_1007);

    // 补充基线文件用于覆盖：反向 100755 -> 100644、纯重命名图片、改名+改内容图片、改名+改权限混合变更
    let base_multi_svg = concat!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"20\" height=\"20\">\n",
        "  <rect x=\"0\" y=\"0\" width=\"2\" height=\"2\" fill=\"#111\"/>\n",
        "  <rect x=\"2\" y=\"0\" width=\"2\" height=\"2\" fill=\"#222\"/>\n",
        "  <rect x=\"4\" y=\"0\" width=\"2\" height=\"2\" fill=\"#333\"/>\n",
        "  <rect x=\"6\" y=\"0\" width=\"2\" height=\"2\" fill=\"#444\"/>\n",
        "  <rect x=\"8\" y=\"0\" width=\"2\" height=\"2\" fill=\"#555\"/>\n",
        "  <rect x=\"10\" y=\"0\" width=\"2\" height=\"2\" fill=\"#666\"/>\n",
        "  <rect x=\"12\" y=\"0\" width=\"2\" height=\"2\" fill=\"#777\"/>\n",
        "  <rect x=\"14\" y=\"0\" width=\"2\" height=\"2\" fill=\"#888\"/>\n",
        "</svg>\n",
    );
    let updated_multi_svg = base_multi_svg
        .replace("width=\"20\" height=\"20\"", "width=\"40\" height=\"30\"")
        .replace("#888", "#999");

    // 另建独立仓库验证附加元数据场景，以免破坏 media_and_metadata 既有暂存态
    let extra_repo = FixtureRepo::normal_repo(2026_1017);
    extra_repo
        .try_write_repo_file("scripts/down_mode.sh", b"#!/bin/sh\necho down\n")
        .expect("write down_mode.sh");
    let down_path = extra_repo.path().join("scripts/down_mode.sh");
    set_executable_permissions(&down_path).expect("chmod +x down_mode.sh");
    extra_repo
        .try_write_repo_file("assets/pure_old.png", &make_valid_png_header(12, 12))
        .expect("write pure_old.png");
    extra_repo
        .try_write_repo_file("assets/ren_old.svg", base_multi_svg.as_bytes())
        .expect("write ren_old.svg");
    extra_repo
        .try_write_repo_file("scripts/ren_mode_old.sh", b"#!/bin/sh\necho rename+mode\n")
        .expect("write ren_mode_old.sh");
    run_fixture_git_ok(&extra_repo, &["add", "-A"]);
    run_fixture_git_ok(
        &extra_repo,
        &["update-index", "--chmod=+x", "scripts/down_mode.sh"],
    );
    run_fixture_git_ok(&extra_repo, &["commit", "-m", "chore: extra metadata base"]);

    // 1. 反向纯权限 100755 -> 100644
    run_fixture_git_ok(
        &extra_repo,
        &["update-index", "--chmod=-x", "scripts/down_mode.sh"],
    );
    // 2. 纯重命名图片（同 blob 同权限）
    run_fixture_git_ok(
        &extra_repo,
        &["mv", "assets/pure_old.png", "assets/pure_new.png"],
    );
    // 3. 改名 + 改内容图片（SVG 高相似度）
    run_fixture_git_ok(
        &extra_repo,
        &["mv", "assets/ren_old.svg", "assets/ren_new.svg"],
    );
    extra_repo
        .try_write_repo_file("assets/ren_new.svg", updated_multi_svg.as_bytes())
        .expect("update ren_new.svg");
    run_fixture_git_ok(&extra_repo, &["add", "assets/ren_new.svg"]);
    // 4. 改名 + 改权限（混合变更，不得判为 RenameOnly 或 ModeOnly）
    run_fixture_git_ok(
        &extra_repo,
        &["mv", "scripts/ren_mode_old.sh", "scripts/ren_mode_new.sh"],
    );
    run_fixture_git_ok(
        &extra_repo,
        &["update-index", "--chmod=+x", "scripts/ren_mode_new.sh"],
    );

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open media_and_metadata");

        // scripts/run.sh: 100644 -> 100755 ModeOnly
        let script_mode = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "scripts/run.sh",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-script-mode",
            ),
        )
        .await
        .expect("script mode diff");
        assert_eq!(script_mode.kind, DiffKind::ModeOnly);
        assert_eq!(script_mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(script_mode.new_mode.as_deref(), Some("100755"));
        assert!(script_mode.lines.is_empty());
        assert_eq!(script_mode.hunk_count, 0);
        assert!(script_mode.image_diff.is_none());

        // assets/mode_only.gif: 图片仅改权限也判 ModeOnly（绝非 Binary，无文本 hunk）
        let gif_mode = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/mode_only.gif",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-gif-mode",
            ),
        )
        .await
        .expect("gif mode diff");
        assert_eq!(gif_mode.kind, DiffKind::ModeOnly);
        assert_eq!(gif_mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(gif_mode.new_mode.as_deref(), Some("100755"));
        assert!(gif_mode.lines.is_empty());
        assert_eq!(gif_mode.hunk_count, 0);
        assert!(gif_mode.image_diff.is_none());

        // docs/renamed.md: 纯重命名 RenameOnly
        let pure_rename = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "docs/renamed.md",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-pure-rename",
            ),
        )
        .await
        .expect("pure rename diff");
        assert_eq!(pure_rename.kind, DiffKind::RenameOnly);
        assert_eq!(pure_rename.old_path.as_deref(), Some("docs/original.md"));
        assert_eq!(pure_rename.new_path.as_deref(), Some("docs/renamed.md"));
        assert_eq!(pure_rename.old_mode.as_deref(), Some("100644"));
        assert_eq!(pure_rename.new_mode.as_deref(), Some("100644"));
        assert!(pure_rename.lines.is_empty());
        assert_eq!(pure_rename.hunk_count, 0);

        // docs/modify_rename_new.md: 改名 + 改内容 -> Text 且保留 old_path / new_path
        let mixed_text = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "docs/modify_rename_new.md",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-mixed-text",
            ),
        )
        .await
        .expect("mixed rename+content text diff");
        assert_eq!(mixed_text.kind, DiffKind::Text);
        assert_eq!(
            mixed_text.old_path.as_deref(),
            Some("docs/modify_rename_old.md")
        );
        assert_eq!(
            mixed_text.new_path.as_deref(),
            Some("docs/modify_rename_new.md")
        );
        assert!(mixed_text.hunk_count >= 1);
        assert!(!mixed_text.lines.is_empty());

        // 附加场景仓库验证
        let (extra_handle, extra_snap) = manager
            .open_repo_handle(extra_repo.path(), None)
            .await
            .expect("open extra metadata repo");

        let down_mode = read_file_diff(
            &extra_handle,
            build_diff_req(
                &extra_snap.repo_id,
                "scripts/down_mode.sh",
                DiffBasis::Staged,
                extra_snap.state_version,
                extra_snap.index_version,
                "req-down-mode",
            ),
        )
        .await
        .expect("100755 -> 100644 mode diff");
        assert_eq!(down_mode.kind, DiffKind::ModeOnly);
        assert_eq!(down_mode.old_mode.as_deref(), Some("100755"));
        assert_eq!(down_mode.new_mode.as_deref(), Some("100644"));
        assert!(down_mode.lines.is_empty());

        let pure_img_rename = read_file_diff(
            &extra_handle,
            build_diff_req(
                &extra_snap.repo_id,
                "assets/pure_new.png",
                DiffBasis::Staged,
                extra_snap.state_version,
                extra_snap.index_version,
                "req-pure-img-rename",
            ),
        )
        .await
        .expect("pure image rename diff");
        assert_eq!(pure_img_rename.kind, DiffKind::RenameOnly);
        assert_eq!(
            pure_img_rename.old_path.as_deref(),
            Some("assets/pure_old.png")
        );
        assert_eq!(
            pure_img_rename.new_path.as_deref(),
            Some("assets/pure_new.png")
        );
        assert!(pure_img_rename.image_diff.is_none());

        let mixed_img = read_file_diff(
            &extra_handle,
            build_diff_req(
                &extra_snap.repo_id,
                "assets/ren_new.svg",
                DiffBasis::Staged,
                extra_snap.state_version,
                extra_snap.index_version,
                "req-mixed-img",
            ),
        )
        .await
        .expect("rename+modify image diff");
        assert_eq!(mixed_img.kind, DiffKind::Image);
        assert_eq!(mixed_img.old_path.as_deref(), Some("assets/ren_old.svg"));
        assert_eq!(mixed_img.new_path.as_deref(), Some("assets/ren_new.svg"));
        let mixed_meta = mixed_img.image_diff.as_ref().expect("image_diff");
        let old_svg = mixed_meta.old_side.as_ref().expect("old svg side");
        let new_svg = mixed_meta.new_side.as_ref().expect("new svg side");
        assert_eq!((old_svg.width, old_svg.height), (20, 20));
        assert_eq!((new_svg.width, new_svg.height), (40, 30));

        let ren_and_mode = read_file_diff(
            &extra_handle,
            build_diff_req(
                &extra_snap.repo_id,
                "scripts/ren_mode_new.sh",
                DiffBasis::Staged,
                extra_snap.state_version,
                extra_snap.index_version,
                "req-ren-mode",
            ),
        )
        .await
        .expect("rename+mode diff");
        // P1-07: 同 blob 复合纯元数据（rename + mode）归类为 RenameOnly 并同时保留双侧路径与权限
        assert_eq!(ren_and_mode.kind, DiffKind::RenameOnly);
        assert!(ren_and_mode.lines.is_empty());
        assert_eq!(
            ren_and_mode.old_path.as_deref(),
            Some("scripts/ren_mode_old.sh")
        );
        assert_eq!(
            ren_and_mode.new_path.as_deref(),
            Some("scripts/ren_mode_new.sh")
        );
        assert_eq!(ren_and_mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(ren_and_mode.new_mode.as_deref(), Some("100755"));

        let _ = release_image_previews_for_repo(&snap.repo_id);
        let _ = release_image_previews_for_repo(&extra_snap.repo_id);
    });
}

#[test]
fn wave_10e_stale_state_version_guards() {
    let repo = FixtureRepo::media_and_metadata(2026_1008);
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo for stale state test");

        // 过期 state_version
        let stale_state_err = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/sample.png",
                DiffBasis::Staged,
                snap.state_version + 5,
                snap.index_version,
                "req-stale-state",
            ),
        )
        .await
        .expect_err("mismatched state_version must return StaleState");
        assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_state_err.latest_state_version,
            Some(snap.state_version)
        );
        assert_eq!(
            stale_state_err.latest_index_version,
            Some(snap.index_version)
        );

        // 过期 index_version
        let stale_index_err = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "scripts/run.sh",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version + 3,
                "req-stale-index",
            ),
        )
        .await
        .expect_err("mismatched index_version must return StaleState");
        assert_eq!(stale_index_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_index_err.latest_state_version,
            Some(snap.state_version)
        );
        assert_eq!(
            stale_index_err.latest_index_version,
            Some(snap.index_version)
        );
    });
}

#[test]
fn wave_10e_ipc_wiring_repo_get_diff_and_ai_stream_cancel() {
    let repo = FixtureRepo::media_and_metadata(2026_1009);

    // 校验 AiRuntimeConfig 非法输入拒绝（不污染进程全局配置）
    let bad_cfg = AiRuntimeConfig {
        char_budget: 0,
        ..AiRuntimeConfig::default()
    };
    let bad_cfg_err = set_ai_runtime_config(bad_cfg).expect_err("zero char_budget must fail");
    assert_eq!(bad_cfg_err.code, AppErrorCode::InvalidInput);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("commands::repo_open must succeed");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        // 1. commands::repo_get_diff 与 dispatch_ipc_smoke 路由验证（Image / ModeOnly / RenameOnly / Text / StaleState）
        let img_diff = commands::repo_get_diff(build_diff_req(
            &snap.repo_id,
            "assets/sample.png",
            DiffBasis::Staged,
            snap.state_version,
            snap.index_version,
            "ipc-img-1",
        ))
        .await
        .expect("commands::repo_get_diff for image");
        assert_eq!(img_diff.kind, DiffKind::Image);
        let staged_png_handle = img_diff
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .and_then(|s| s.preview_handle.clone())
            .expect("staged png preview_handle");

        let smoke_val = dispatch_ipc_smoke(
            "repo_get_diff",
            json!({
                "request": build_diff_req(
                    &snap.repo_id,
                    "assets/sample.png",
                    DiffBasis::Staged,
                    snap.state_version,
                    snap.index_version,
                    "ipc-smoke-img",
                )
            }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_get_diff");
        let smoke_resp: DiffResponse =
            serde_json::from_value(smoke_val).expect("deserialize smoke DiffResponse");
        assert_eq!(smoke_resp.kind, DiffKind::Image);
        assert_eq!(
            smoke_resp
                .image_diff
                .as_ref()
                .and_then(|m| m.old_side.as_ref())
                .map(|s| (s.width, s.height)),
            Some((2, 2))
        );

        let mode_diff = commands::repo_get_diff(build_diff_req(
            &snap.repo_id,
            "scripts/run.sh",
            DiffBasis::Staged,
            snap.state_version,
            snap.index_version,
            "ipc-mode-1",
        ))
        .await
        .expect("commands::repo_get_diff for mode");
        assert_eq!(mode_diff.kind, DiffKind::ModeOnly);

        let rename_diff = commands::repo_get_diff(build_diff_req(
            &snap.repo_id,
            "docs/renamed.md",
            DiffBasis::Staged,
            snap.state_version,
            snap.index_version,
            "ipc-rename-1",
        ))
        .await
        .expect("commands::repo_get_diff for rename");
        assert_eq!(rename_diff.kind, DiffKind::RenameOnly);

        let stale_err = commands::repo_get_diff(build_diff_req(
            &snap.repo_id,
            "assets/sample.png",
            DiffBasis::Staged,
            snap.state_version + 99,
            snap.index_version,
            "ipc-stale-1",
        ))
        .await
        .expect_err("stale version via commands::repo_get_diff must fail");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);

        // 2. AI 生成参数与版本校验 + 流式成功
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);

        let ok_script = SseScript::new()
            .push_chunk_str(&make_openai_sse_chunk("feat(diff): "), Duration::ZERO)
            .push_chunk_str(
                &make_openai_sse_chunk("add image preview and metadata diff\n\n"),
                Duration::from_millis(5),
            )
            .push_chunk_str(
                &make_openai_sse_chunk("- Parse 6 image formats in pure Rust"),
                Duration::from_millis(5),
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO);

        let amend_ok_script = SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("chore(amend): update baseline media diff\n\n"),
                Duration::ZERO,
            )
            .push_chunk_str(
                &make_openai_sse_chunk("- Amend mode accepts current HEAD baseOid"),
                Duration::from_millis(5),
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO);

        let hang_script = SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("chore(wip): streaming commit summary "),
                Duration::ZERO,
            )
            .with_hang_after_chunks(true)
            .with_io_timeout(Duration::from_secs(5));

        let server = MockSseServer::start_sequence(vec![ok_script, amend_ok_script, hang_script])
            .expect("start MockSseServer");

        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-test-10e4-valid-key"),
                &server.url("/v1"),
            )
            .expect("seed memory keychain bound to local mock SSE endpoint");

        let client_cfg = AiClientConfig {
            base_url: server.url("/v1"),
            model: "gpt-4o-mini".to_string(),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 3_000,
            keychain_account: "default".to_string(),
            ..AiClientConfig::default()
        };

        // 2a. 非法请求参数拒绝（空 request_id / draft_revision == 0）
        let invalid_req = AiGenerateCommitRequest {
            repo_id: snap.repo_id.clone(),
            request_id: "   ".to_string(),
            operation_id: "op-ai-invalid".to_string(),
            index_version: snap.index_version,
            commit_mode: AiCommitMode::Normal,
            base_oid: snap.head_oid.clone(),
            draft_revision: 1,
            config_version: None,
            expected_base_url: None,
            expected_model: None,
        };
        let invalid_err = commands::ai_generate_commit_message_with_sink(
            invalid_req,
            &client_cfg,
            AiContextOptions::default(),
            &keychain,
            |_| {},
        )
        .await
        .expect_err("blank request_id must fail");
        assert_eq!(invalid_err.code, AppErrorCode::InvalidInput);

        let zero_draft_req = AiGenerateCommitRequest {
            repo_id: snap.repo_id.clone(),
            request_id: "ai-req-zero-draft".to_string(),
            operation_id: "op-ai-zero-draft".to_string(),
            index_version: snap.index_version,
            commit_mode: AiCommitMode::Normal,
            base_oid: snap.head_oid.clone(),
            draft_revision: 0,
            config_version: None,
            expected_base_url: None,
            expected_model: None,
        };
        let zero_draft_err = commands::ai_generate_commit_message_with_sink(
            zero_draft_req,
            &client_cfg,
            AiContextOptions::default(),
            &keychain,
            |_| {},
        )
        .await
        .expect_err("draft_revision == 0 must fail");
        assert_eq!(zero_draft_err.code, AppErrorCode::InvalidInput);

        // 2b. 过期 index_version / base_oid 错配 -> StaleState 且零网络请求
        let stale_ai_req = AiGenerateCommitRequest {
            repo_id: snap.repo_id.clone(),
            request_id: "ai-req-stale-idx".to_string(),
            operation_id: "op-ai-stale-idx".to_string(),
            index_version: snap.index_version + 1,
            commit_mode: AiCommitMode::Normal,
            base_oid: snap.head_oid.clone(),
            draft_revision: 1,
            config_version: None,
            expected_base_url: None,
            expected_model: None,
        };
        let stale_ai_err = commands::ai_generate_commit_message_with_sink(
            stale_ai_req,
            &client_cfg,
            AiContextOptions::default(),
            &keychain,
            |_| {},
        )
        .await
        .expect_err("stale index_version must return StaleState");
        assert_eq!(stale_ai_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_ai_err.latest_index_version, Some(snap.index_version));

        let wrong_base_req = AiGenerateCommitRequest {
            repo_id: snap.repo_id.clone(),
            request_id: "ai-req-wrong-base".to_string(),
            operation_id: "op-ai-wrong-base".to_string(),
            index_version: snap.index_version,
            commit_mode: AiCommitMode::Normal,
            base_oid: Some("0000000000000000000000000000000000000000".to_string()),
            draft_revision: 1,
            config_version: None,
            expected_base_url: None,
            expected_model: None,
        };
        let wrong_base_err = commands::ai_generate_commit_message_with_sink(
            wrong_base_req,
            &client_cfg,
            AiContextOptions::default(),
            &keychain,
            |_| {},
        )
        .await
        .expect_err("mismatched base_oid must return StaleState");
        assert_eq!(wrong_base_err.code, AppErrorCode::StaleState);
        assert!(
            server.recorded_requests().is_empty(),
            "validation failures must not trigger HTTP requests"
        );

        // 2c. 正常流式生成：有序 Delta 帧 + 唯一 Completed 终态帧，完成后注册表自动清理
        let ok_req_id = "ai-req-10e4-ok".to_string();
        let ok_op_id = "op-ai-10e4-ok".to_string();
        let ok_frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let ok_frames_cb = Arc::clone(&ok_frames);
        let gen_result = commands::ai_generate_commit_message_with_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: ok_req_id.clone(),
                operation_id: ok_op_id.clone(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 2,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &client_cfg,
            AiContextOptions::default(),
            &keychain,
            move |frame| {
                ok_frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect("ai generation must succeed");

        assert_eq!(
            gen_result.parsed.subject,
            "feat(diff): add image preview and metadata diff"
        );
        assert!(gen_result.parsed.body.contains("Parse 6 image formats"));
        assert!(!shared_ai_session_registry().contains(&ok_req_id));

        let captured_ok = ok_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(captured_ok.len() >= 2);
        let mut prev_seq = 0u64;
        for frame in &captured_ok {
            let seq = match frame {
                IpcStreamFrame::Delta {
                    request_id,
                    operation_id,
                    seq,
                    ..
                } => {
                    assert_eq!(request_id, &ok_req_id);
                    assert_eq!(operation_id, &ok_op_id);
                    *seq
                }
                IpcStreamFrame::Completed {
                    request_id,
                    operation_id,
                    seq,
                    state_version,
                } => {
                    assert_eq!(request_id, &ok_req_id);
                    assert_eq!(operation_id, &ok_op_id);
                    assert_eq!(*state_version, snap.state_version);
                    *seq
                }
                other => panic!("unexpected frame in success stream: {other:?}"),
            };
            assert!(seq > prev_seq, "frame seq must strictly increase");
            prev_seq = seq;
        }
        assert!(matches!(
            captured_ok.last(),
            Some(IpcStreamFrame::Completed { .. })
        ));

        // 2d. Amend 模式传入过期/错误 base_oid -> 返回 StaleState、发射唯一 Failed 帧且不发起网络请求
        let amend_ctx_opts = AiContextOptions {
            commit_mode: AiCommitMode::Amend,
            ..AiContextOptions::default()
        };
        let amend_stale_frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let amend_stale_cb = Arc::clone(&amend_stale_frames);
        let amend_stale_err = commands::ai_generate_commit_message_with_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "ai-req-10e4-amend-stale".to_string(),
                operation_id: "op-ai-10e4-amend-stale".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Amend,
                base_oid: Some("1111111111111111111111111111111111111111".to_string()),
                draft_revision: 3,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &client_cfg,
            amend_ctx_opts.clone(),
            &keychain,
            move |frame| {
                amend_stale_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect_err("Amend mode with stale base_oid must return StaleState");
        assert_eq!(amend_stale_err.code, AppErrorCode::StaleState);
        assert!(!shared_ai_session_registry().contains("ai-req-10e4-amend-stale"));
        let captured_amend_stale = amend_stale_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(captured_amend_stale.len(), 1);
        assert!(matches!(
            &captured_amend_stale[0],
            IpcStreamFrame::Failed { error, .. } if error.code == AppErrorCode::StaleState
        ));
        assert_eq!(
            server.recorded_requests().len(),
            1,
            "stale Amend base_oid must not trigger HTTP request"
        );

        // 2e. Amend 模式传入前端快照 snap.head_oid（与后端解析的 EMPTY_TREE/HEAD^1 不同）必须成功完成
        let amend_ok_req_id = "ai-req-10e4-amend-ok".to_string();
        let amend_ok_frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let amend_ok_cb = Arc::clone(&amend_ok_frames);
        let amend_result = commands::ai_generate_commit_message_with_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: amend_ok_req_id.clone(),
                operation_id: "op-ai-10e4-amend-ok".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Amend,
                base_oid: snap.head_oid.clone(),
                draft_revision: 4,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &client_cfg,
            amend_ctx_opts,
            &keychain,
            move |frame| {
                amend_ok_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect("Amend mode with current HEAD base_oid must succeed");
        assert_eq!(
            amend_result.parsed.subject,
            "chore(amend): update baseline media diff"
        );
        assert!(!shared_ai_session_registry().contains(&amend_ok_req_id));
        let captured_amend_ok = amend_ok_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(matches!(
            captured_amend_ok.last(),
            Some(IpcStreamFrame::Completed { state_version, .. })
                if *state_version == snap.state_version
        ));

        // 3. 流中通过真实 commands::ai_cancel_generation 取消，验证底层断连、唯一 Cancelled 帧与注册表回收
        let cancel_req_id = "ai-req-10e4-cancel".to_string();
        let cancel_op_id = "op-ai-10e4-cancel".to_string();
        let cancel_frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let cancel_frames_cb = Arc::clone(&cancel_frames);

        let task_req = AiGenerateCommitRequest {
            repo_id: snap.repo_id.clone(),
            request_id: cancel_req_id.clone(),
            operation_id: cancel_op_id.clone(),
            index_version: snap.index_version,
            commit_mode: AiCommitMode::Normal,
            base_oid: snap.head_oid.clone(),
            draft_revision: 3,
            config_version: None,
            expected_base_url: None,
            expected_model: None,
        };

        let gen_handle = tokio::spawn(async move {
            commands::ai_generate_commit_message_with_sink(
                task_req,
                &client_cfg,
                AiContextOptions::default(),
                &keychain,
                move |frame| {
                    cancel_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                },
            )
            .await
        });

        // 等待首个 Delta 到达，确保活动会话已注册且已进入 SSE 挂起状态
        let wait_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let has_delta = cancel_frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|f| matches!(f, IpcStreamFrame::Delta { .. }));
            if has_delta && shared_ai_session_registry().contains(&cancel_req_id) {
                break;
            }
            assert!(
                Instant::now() < wait_deadline,
                "timed out waiting for initial AI Delta frame before cancel"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // 调用生产 IPC 取消命令
        commands::ai_cancel_generation(cancel_req_id.clone())
            .expect("commands::ai_cancel_generation must succeed");

        let cancel_result = gen_handle.await.expect("join cancelled ai task");
        let cancel_err = cancel_result.expect_err("cancelled AI task must return Cancelled error");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert!(!shared_ai_session_registry().contains(&cancel_req_id));

        let captured_cancel = cancel_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let terminal_count = captured_cancel
            .iter()
            .filter(|f| {
                matches!(
                    f,
                    IpcStreamFrame::Completed { .. }
                        | IpcStreamFrame::Failed { .. }
                        | IpcStreamFrame::Cancelled { .. }
                )
            })
            .count();
        assert_eq!(terminal_count, 1, "must emit exactly one terminal frame");
        assert!(matches!(
            captured_cancel.last(),
            Some(IpcStreamFrame::Cancelled {
                request_id,
                operation_id,
                ..
            }) if request_id == &cancel_req_id && operation_id == &cancel_op_id
        ));

        let disconnect = server
            .wait_for_disconnect(2, Duration::from_secs(2))
            .expect("SSE server must observe disconnect on cancel");
        assert!(
            matches!(
                disconnect,
                DisconnectReason::ClientClosed | DisconnectReason::ClientReset
            ),
            "unexpected disconnect reason: {disconnect:?}"
        );

        // 幂等重复取消与空 request_id 拒绝
        let repeated_cancel = commands::ai_cancel_generation(cancel_req_id)
            .expect_err("repeated cancel on non-active request must return StaleState (10E P0-06)");
        assert_eq!(repeated_cancel.code, AppErrorCode::StaleState);
        let empty_cancel = commands::ai_cancel_generation("   ".to_string())
            .expect_err("blank request_id cancel must fail");
        assert_eq!(empty_cancel.code, AppErrorCode::InvalidInput);

        // 关闭仓库应自动释放该仓库所有安全图片预览句柄
        assert!(guard.close_async().await);
        let after_close_err = resolve_image_preview_handle(
            &staged_png_handle,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect_err("closing repo must invalidate cached preview handles");
        assert_eq!(after_close_err.code, AppErrorCode::StaleState);
    });
}

/// 串行化修改进程级 AI 运行时配置的集成测试，避免并发测试互相污染全局配置
fn ai_config_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 退出作用域时自动清除进程级 AI 运行时配置，保证默认未配置基线不被残留污染
struct AiRuntimeConfigResetGuard;

impl Drop for AiRuntimeConfigResetGuard {
    fn drop(&mut self) {
        clear_ai_runtime_config();
    }
}

#[test]
fn wave_10e_r1_p0_04_ai_config_no_default_fallback_and_endpoint_switching() {
    let repo = FixtureRepo::normal_repo(2026_1011);
    repo.try_write_repo_file("src/feature.rs", b"pub fn feature_v1() -> u32 { 42 }\n")
        .expect("write src/feature.rs");
    run_fixture_git_ok(&repo, &["add", "src/feature.rs"]);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let _cfg_lock = ai_config_test_lock().lock().await;
        clear_ai_runtime_config();
        let _reset_guard = AiRuntimeConfigResetGuard;

        assert!(!is_ai_runtime_configured());
        assert!(get_configured_ai_runtime_config().is_none());

        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for P0-04 test");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);

        // 1. 未配置态：生产入口必须直接拒绝，绝不回退默认 https://api.openai.com/v1 / gpt-4o-mini
        let unconfigured_err = commands::ai_generate_commit_message_production_with_keychain(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-04-unconfigured".to_string(),
                operation_id: "op-p0-04-unconfigured".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(1),
                expected_base_url: None,
                expected_model: None,
            },
            &keychain,
            |_| Ok(()),
        )
        .await
        .expect_err("unconfigured AI runtime must be rejected without default fallback");
        assert_eq!(unconfigured_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            unconfigured_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("ai_not_configured")
        );

        let script_a = SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("feat(endpoint-a): routed to local server A\n"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO);
        let script_b = SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("feat(endpoint-b): routed to local server B\n"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO);
        let server_a = MockSseServer::start_sequence(vec![script_a]).expect("start server A");
        let server_b = MockSseServer::start_sequence(vec![script_b]).expect("start server B");

        // 2. 通过 action_dispatch("ai.config.sync:<json>") 配置端点 A（携带单调递增 configVersion）但凭据未就绪 -> AuthFailed 且零 HTTP 请求
        let base_config_version = get_confirmed_ai_config_version();
        let ver_a_no_key = base_config_version + 1;
        let ver_a_ready = base_config_version + 2;
        let ver_b_ready = base_config_version + 3;
        let ver_b_clear = base_config_version + 4;

        let sync_a_no_key = format!(
            "ai.config.sync:{}",
            json!({
                "configVersion": ver_a_no_key,
                "baseUrl": server_a.url("/v1"),
                "model": "local-model-a",
                "keychainAccount": "acct-a",
                "charBudget": 4000,
                "includeRecentTitles": false,
                "apiKeyConfigured": false
            })
        );
        commands::action_dispatch(sync_a_no_key, None)
            .await
            .expect("ai.config.sync should validate and store config");
        assert!(is_ai_runtime_configured());
        assert_eq!(get_confirmed_ai_config_version(), ver_a_no_key);

        let no_cred_err = commands::ai_generate_commit_message_production_with_keychain(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-04-no-cred".to_string(),
                operation_id: "op-p0-04-no-cred".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(ver_a_no_key),
                expected_base_url: Some(server_a.url("/v1")),
                expected_model: Some("local-model-a".to_string()),
            },
            &keychain,
            |_| Ok(()),
        )
        .await
        .expect_err("missing AI credentials must fail before HTTP");
        assert_eq!(no_cred_err.code, AppErrorCode::AuthFailed);
        assert_eq!(
            no_cred_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("ai_credentials_not_configured")
        );
        assert!(server_a.recorded_requests().is_empty());
        assert!(server_b.recorded_requests().is_empty());

        // 3. 写入账号 A 凭据（绑定端点 A）并同步为就绪态 -> 流量真实路由至端点 A
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-local-endpoint-a-secret"),
                &server_a.url("/v1"),
            )
            .expect("set key bound to endpoint A");
        let sync_a_ready = format!(
            "ai.config.sync:{}",
            json!({
                "configVersion": ver_a_ready,
                "baseUrl": server_a.url("/v1"),
                "model": "local-model-a",
                "keychainAccount": "acct-a",
                "charBudget": 4000,
                "includeRecentTitles": false,
                "apiKeyConfigured": true
            })
        );
        commands::action_dispatch(sync_a_ready, None)
            .await
            .expect("sync endpoint A ready");
        assert_eq!(get_confirmed_ai_config_version(), ver_a_ready);

        let res_a = commands::ai_generate_commit_message_production_with_keychain(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-04-run-a".to_string(),
                operation_id: "op-p0-04-run-a".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(ver_a_ready),
                expected_base_url: Some(server_a.url("/v1")),
                expected_model: Some("local-model-a".to_string()),
            },
            &keychain,
            |_| Ok(()),
        )
        .await
        .expect("generation against endpoint A must succeed");
        assert_eq!(
            res_a.parsed.subject,
            "feat(endpoint-a): routed to local server A"
        );
        assert_eq!(server_a.recorded_requests().len(), 1);
        assert!(server_b.recorded_requests().is_empty());
        assert!(
            String::from_utf8_lossy(&server_a.recorded_requests()[0].body)
                .contains("\"model\":\"local-model-a\""),
            "request to endpoint A must carry configured model"
        );

        // 4. 切换至端点 B（绑定端点 B、不同模型、开启 recent titles）-> 流量路由至端点 B 且端点 A 不再收请求
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-local-endpoint-b-secret"),
                &server_b.url("/v1"),
            )
            .expect("set key bound to endpoint B");
        let sync_b_ready = format!(
            "ai.config.sync:{}",
            json!({
                "configVersion": ver_b_ready,
                "baseUrl": server_b.url("/v1"),
                "model": "local-model-b",
                "keychainAccount": "acct-b",
                "charBudget": 6000,
                "includeRecentTitles": true,
                "recentTitleLimit": 4,
                "apiKeyConfigured": true
            })
        );
        commands::action_dispatch(sync_b_ready, None)
            .await
            .expect("sync endpoint B ready");
        assert_eq!(get_confirmed_ai_config_version(), ver_b_ready);

        let res_b = commands::ai_generate_commit_message_production_with_keychain(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-04-run-b".to_string(),
                operation_id: "op-p0-04-run-b".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 2,
                config_version: Some(ver_b_ready),
                expected_base_url: Some(server_b.url("/v1")),
                expected_model: Some("local-model-b".to_string()),
            },
            &keychain,
            |_| Ok(()),
        )
        .await
        .expect("generation against endpoint B must succeed");
        assert_eq!(
            res_b.parsed.subject,
            "feat(endpoint-b): routed to local server B"
        );
        assert_eq!(server_a.recorded_requests().len(), 1);
        assert_eq!(server_b.recorded_requests().len(), 1);
        assert!(
            String::from_utf8_lossy(&server_b.recorded_requests()[0].body)
                .contains("\"model\":\"local-model-b\""),
            "request to endpoint B must carry switched model"
        );

        // 5. 同版本 clear 必须被拒绝（P0-07）；仅严格递增版本 + 匹配基线的 ai.config.clear 才允许清除并推进单调水位
        let bare_clear_err = commands::action_dispatch("ai.config.clear".to_string(), None)
            .await
            .expect_err("bare ai.config.clear must be rejected once watermark > 0");
        assert_eq!(bare_clear_err.code, AppErrorCode::StaleState);
        assert!(is_ai_runtime_configured());

        let same_ver_clear_err = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                json!({ "configVersion": ver_b_ready })
            ),
            None,
        )
        .await
        .expect_err("same-version ai.config.clear must be rejected");
        assert_eq!(same_ver_clear_err.code, AppErrorCode::StaleState);
        assert!(is_ai_runtime_configured());

        let clear_res = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                json!({
                    "configVersion": ver_b_clear,
                    "expectedBaseConfigVersion": ver_b_ready
                })
            ),
            None,
        )
        .await
        .expect("strictly newer versioned ai.config.clear must succeed");
        assert_eq!(
            clear_res,
            Some(json!({
                "confirmedConfigVersion": ver_b_clear,
                "activeConfigVersion": serde_json::Value::Null
            }))
        );
        assert!(!is_ai_runtime_configured());
        assert_eq!(get_confirmed_ai_config_version(), ver_b_clear);
        let after_clear_err = commands::ai_generate_commit_message_production_with_keychain(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-04-after-clear".to_string(),
                operation_id: "op-p0-04-after-clear".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 3,
                config_version: Some(ver_b_ready),
                expected_base_url: Some(server_b.url("/v1")),
                expected_model: Some("local-model-b".to_string()),
            },
            &keychain,
            |_| Ok(()),
        )
        .await
        .expect_err("cleared AI runtime config must reject generation");
        assert_eq!(after_clear_err.code, AppErrorCode::InvalidInput);
        assert_eq!(server_b.recorded_requests().len(), 1);

        assert!(guard.close_async().await);
    });
}

/// 从 `action_dispatch("ai.secret.status", None)` 的 `Ok(Some(..))` 或 `Err(AppError)` 双分支统一提取 `confirmedConfigVersion`
fn extract_secret_status_confirmed_version(
    res: Result<Option<serde_json::Value>, AppError>,
) -> u64 {
    match res {
        Ok(Some(val)) => {
            let from_details = val
                .get("details")
                .and_then(|d| d.get("confirmedConfigVersion"))
                .and_then(|v| v.as_u64());
            let from_top = val
                .get("confirmedConfigVersion")
                .and_then(|v| v.as_u64());
            assert_eq!(
                from_details, from_top,
                "ai.secret.status Ok payload must expose consistent details.confirmedConfigVersion: {val}"
            );
            from_details.expect("ai.secret.status Ok payload must include details.confirmedConfigVersion")
        }
        Ok(None) => {
            panic!("ai.secret.status Ok branch must return payload containing confirmedConfigVersion")
        }
        Err(err) => err
            .details
            .as_ref()
            .and_then(|d| d.get("confirmedConfigVersion"))
            .and_then(|v| v.as_u64())
            .unwrap_or_else(|| {
                panic!(
                    "ai.secret.status Err branch must include details.confirmedConfigVersion: {err:?}"
                )
            }),
    }
}

#[test]
fn wave_10e_r2_p0_07_config_version_monotonic_clear_watermark_and_secret_status() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let _cfg_lock = ai_config_test_lock().lock().await;
        clear_ai_runtime_config();
        let _reset_guard = AiRuntimeConfigResetGuard;

        // 基于当前单调水位递增（确保同进程内无论测试执行顺序如何均严格递增）
        let base_ver = get_confirmed_ai_config_version();
        let v1 = base_ver + 1;
        let v2 = base_ver + 2;
        let v3 = base_ver + 3;
        let v4 = base_ver + 4;

        // 1. 首次版本化同步 v1 成功并推进确认水位
        let sync_v1 = format!(
            "ai.config.sync:{}",
            json!({
                "configVersion": v1,
                "baseUrl": "http://127.0.0.1:11434/v1",
                "model": "p0-07-model-v1"
            })
        );
        commands::action_dispatch(sync_v1.clone(), None)
            .await
            .expect("versioned sync v1 must succeed");
        assert!(is_ai_runtime_configured());
        assert_eq!(get_confirmed_ai_config_version(), v1);
        assert_eq!(
            get_configured_ai_runtime_config()
                .expect("active v1 config")
                .client_config
                .model,
            "p0-07-model-v1"
        );

        // 核对 ai.secret.status 返回当前 confirmedConfigVersion == v1
        let status_v1 = commands::action_dispatch("ai.secret.status".to_string(), None).await;
        assert_eq!(extract_secret_status_confirmed_version(status_v1), v1);

        // 2. 版本化同步后，缺省 configVersion / null configVersion / 重复旧版本均必须被 StaleState 拒收
        let missing_ver_payload = format!(
            "ai.config.sync:{}",
            json!({
                "baseUrl": "http://127.0.0.1:11434/v1",
                "model": "p0-07-model-missing-ver"
            })
        );
        let missing_err = commands::action_dispatch(missing_ver_payload.clone(), None)
            .await
            .expect_err("omitted configVersion after versioned sync must be rejected");
        assert_eq!(missing_err.code, AppErrorCode::StaleState);
        assert_eq!(
            missing_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("stale_config_version")
        );
        assert_eq!(
            missing_err
                .details
                .as_ref()
                .and_then(|d| d.get("confirmedConfigVersion"))
                .and_then(|v| v.as_u64()),
            Some(v1)
        );

        let null_ver_payload = format!(
            "ai.config.sync:{}",
            json!({
                "configVersion": serde_json::Value::Null,
                "baseUrl": "http://127.0.0.1:11434/v1",
                "model": "p0-07-model-null-ver"
            })
        );
        let null_err = commands::action_dispatch(null_ver_payload.clone(), None)
            .await
            .expect_err("null configVersion after versioned sync must be rejected");
        assert_eq!(null_err.code, AppErrorCode::StaleState);

        let replay_v1_err = commands::action_dispatch(sync_v1.clone(), None)
            .await
            .expect_err("replaying same configVersion v1 must be rejected");
        assert_eq!(replay_v1_err.code, AppErrorCode::StaleState);

        // 活跃配置仍完整保持 v1，未被非法同步覆盖
        assert_eq!(
            get_configured_ai_runtime_config()
                .expect("active v1 preserved")
                .client_config
                .model,
            "p0-07-model-v1"
        );

        // 3. 推进到 v2 并核对 ai.secret.status 返回 confirmedConfigVersion == v2
        let sync_v2 = format!(
            "ai.config.sync:{}",
            json!({
                "configVersion": v2,
                "baseUrl": "http://127.0.0.1:11434/v1",
                "model": "p0-07-model-v2"
            })
        );
        commands::action_dispatch(sync_v2.clone(), None)
            .await
            .expect("versioned sync v2 must succeed");
        assert_eq!(get_confirmed_ai_config_version(), v2);
        let status_v2 = commands::action_dispatch("ai.secret.status".to_string(), None).await;
        assert_eq!(extract_secret_status_confirmed_version(status_v2), v2);

        // 4. 缺失、过期或同版本的 ai.config.clear 必须被 StaleState 拒收；携带严格大于水位且基线匹配的版本清除才生效并推进单调水位至 v3
        let stale_clear_bare = commands::action_dispatch("ai.config.clear".to_string(), None)
            .await
            .expect_err("bare ai.config.clear must be rejected when watermark > 0");
        assert_eq!(stale_clear_bare.code, AppErrorCode::StaleState);
        let stale_clear_old = commands::action_dispatch(
            format!("ai.config.clear:{}", json!({ "configVersion": v1 })),
            None,
        )
        .await
        .expect_err("stale ai.config.clear with version < watermark must be rejected");
        assert_eq!(stale_clear_old.code, AppErrorCode::StaleState);
        let stale_clear_same = commands::action_dispatch(
            format!("ai.config.clear:{}", json!({ "configVersion": v2 })),
            None,
        )
        .await
        .expect_err("same-version ai.config.clear (== watermark) must be rejected");
        assert_eq!(stale_clear_same.code, AppErrorCode::StaleState);
        assert!(is_ai_runtime_configured());

        let clear_v3_res = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                json!({ "configVersion": v3, "expectedBaseConfigVersion": v2 })
            ),
            None,
        )
        .await
        .expect("strictly newer versioned ai.config.clear with matching baseline must succeed");
        assert_eq!(
            clear_v3_res,
            Some(json!({
                "confirmedConfigVersion": v3,
                "activeConfigVersion": serde_json::Value::Null
            }))
        );
        assert!(!is_ai_runtime_configured());
        assert!(get_configured_ai_runtime_config().is_none());
        assert_eq!(
            get_confirmed_ai_config_version(),
            v3,
            "ai.config.clear must advance monotonic confirmedConfigVersion watermark"
        );

        let status_after_clear =
            commands::action_dispatch("ai.secret.status".to_string(), None).await;
        assert_eq!(
            extract_secret_status_confirmed_version(status_after_clear),
            v3
        );

        let sync_v3_blocked = format!(
            "ai.config.sync:{}",
            json!({
                "configVersion": v3,
                "baseUrl": "http://127.0.0.1:11434/v1",
                "model": "p0-07-model-v3-blocked"
            })
        );
        for stale_payload in [
            &sync_v1,
            &sync_v2,
            &sync_v3_blocked,
            &missing_ver_payload,
            &null_ver_payload,
        ] {
            let err = commands::action_dispatch((*stale_payload).clone(), None)
                .await
                .expect_err("stale or unversioned payload must NOT resurrect config after clear");
            assert_eq!(err.code, AppErrorCode::StaleState);
            assert!(
                !is_ai_runtime_configured(),
                "rejected stale payload must keep runtime config cleared"
            );
        }

        // 5. 仅严格大于水位的新版本 v4 才允许重新生效，且 ai.secret.status 同步反映 v4
        let sync_v4 = format!(
            "ai.config.sync:{}",
            json!({
                "configVersion": v4,
                "expectedBaseConfigVersion": v3,
                "baseUrl": "http://127.0.0.1:11434/v1",
                "model": "p0-07-model-v4"
            })
        );
        let sync_v4_res = commands::action_dispatch(sync_v4, None)
            .await
            .expect("newer configVersion v4 must succeed after clear");
        assert_eq!(
            sync_v4_res,
            Some(json!({
                "confirmedConfigVersion": v4,
                "activeConfigVersion": v4
            }))
        );
        assert!(is_ai_runtime_configured());
        assert_eq!(get_confirmed_ai_config_version(), v4);
        assert_eq!(
            get_configured_ai_runtime_config()
                .expect("active v4 config")
                .client_config
                .model,
            "p0-07-model-v4"
        );
        let status_v4 = commands::action_dispatch("ai.secret.status".to_string(), None).await;
        assert_eq!(extract_secret_status_confirmed_version(status_v4), v4);
    });
}

#[test]
fn wave_10e_r1_p0_05_pre_first_frame_cancel_race_prevents_http_and_reports_status() {
    let repo = FixtureRepo::normal_repo(2026_1012);
    repo.try_write_repo_file("src/pre_cancel.rs", b"pub const X: i32 = 1;\n")
        .expect("write src/pre_cancel.rs");
    run_fixture_git_ok(&repo, &["add", "src/pre_cancel.rs"]);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for P0-05 test");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);

        let server = MockSseServer::start_sequence(vec![SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("should never be sent"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO)])
        .expect("start MockSseServer");
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-p0-05-test-key"),
                &server.url("/v1"),
            )
            .expect("seed key bound to local mock SSE endpoint");
        let client_cfg = AiClientConfig {
            base_url: server.url("/v1"),
            model: "gpt-4o-mini".to_string(),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            keychain_account: "default".to_string(),
            ..AiClientConfig::default()
        };

        // 模拟 cancel 先于 generate 到达（首帧前竞态）
        let pre_req_id = "ai-r1-pre-cancel-race-001".to_string();
        let status = cancel_ai_generation_with_status(&pre_req_id)
            .expect("pre-cancel registration must succeed");
        assert_eq!(status, AiCancelStatus::RecordedPreCancel);

        let frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let err = commands::ai_generate_commit_message_with_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: pre_req_id.clone(),
                operation_id: "op-r1-pre-cancel".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &client_cfg,
            AiContextOptions::default(),
            &keychain,
            move |frame| {
                frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect_err("pre-cancelled generation must immediately abort as Cancelled");

        assert_eq!(err.code, AppErrorCode::Cancelled);
        assert!(
            server.recorded_requests().is_empty(),
            "pre-cancelled request must never send HTTP traffic"
        );
        let captured = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(captured.len(), 1);
        assert!(matches!(
            &captured[0],
            IpcStreamFrame::Cancelled { request_id, seq, .. }
                if request_id == &pre_req_id && *seq == 1
        ));

        // 终态后再次取消准确返回 AlreadyFinished
        let after_status = cancel_ai_generation_with_status(&pre_req_id)
            .expect("cancel after terminal must be idempotent");
        assert_eq!(after_status, AiCancelStatus::AlreadyFinished);
        assert!(!shared_ai_session_registry().contains(&pre_req_id));

        assert!(guard.close_async().await);
    });
}

#[test]
fn wave_10e_r1_p0_03_and_p0_06_action_dispatch_and_real_commit_cancellation() {
    let repo = FixtureRepo::normal_repo(2026_1013);
    let hooks_dir = ExclusiveTempDir::new("turret-10e-r1-cancel-hooks").expect("create hooks dir");
    let hooks_dir_str = hooks_dir.path().to_string_lossy().into_owned();
    run_fixture_git_ok(&repo, &["config", "core.hooksPath", &hooks_dir_str]);
    run_fixture_git_ok(&repo, &["config", "commit.gpgsign", "false"]);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for P0-03/P0-06 test");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        // 1. P0-03：action_dispatch 接通已交付动作，未交付动作继续返回 NotImplemented
        commands::action_dispatch("view.working_copy".to_string(), None)
            .await
            .expect("view.working_copy must succeed");
        let unscheduled = commands::action_dispatch("view.history".to_string(), None)
            .await
            .expect_err("undelivered view.history must remain NotImplemented");
        assert_eq!(unscheduled.code, AppErrorCode::NotImplemented);

        repo.try_write_repo_file("staged_for_cancel.txt", b"cancel me\n")
            .expect("write staged_for_cancel.txt");
        commands::action_dispatch("repo.refresh".to_string(), Some(snap.repo_id.clone()))
            .await
            .expect("repo.refresh must succeed");
        let refreshed = commands::repo_get_snapshot(snap.repo_id.clone())
            .await
            .expect("get refreshed snapshot");
        assert!(refreshed
            .files
            .iter()
            .any(|f| f.repo_path == "staged_for_cancel.txt"));

        let staged = commands::repo_stage_paths(turret_lib::ipc::StagePathsRequest {
            repo_id: snap.repo_id.clone(),
            paths: vec!["staged_for_cancel.txt".to_string()],
            operation_id: "op-stage-r1-cancel".to_string(),
            expected_state_version: refreshed.state_version,
            expected_index_version: refreshed.index_version,
        })
        .await
        .expect("stage file for cancel test");

        // 2. P0-06（全平台）：operation.cancel:<opId> 提前取消提交 -> 返回 Cancelled 且 HEAD 不前进
        let pre_op_id = "op-commit-pre-cancelled-r1".to_string();
        commands::action_dispatch(
            format!("operation.cancel:{pre_op_id}"),
            Some(snap.repo_id.clone()),
        )
        .await
        .expect("pre-cancel operation.cancel must succeed");

        let pre_cancel_err = commands::repo_commit(CommitRequest {
            repo_id: snap.repo_id.clone(),
            subject: "feat: should be pre-cancelled".to_string(),
            body: String::new(),
            amend: false,
            no_verify: false,
            operation_id: pre_op_id,
            expected_state_version: staged.state_version,
            expected_index_version: staged.index_version,
        })
        .await
        .expect_err("pre-cancelled commit must return Cancelled");
        assert_eq!(pre_cancel_err.code, AppErrorCode::Cancelled);
        let after_pre = commands::repo_get_snapshot(snap.repo_id.clone())
            .await
            .expect("snapshot after pre-cancel");
        assert_eq!(after_pre.head_oid, staged.head_oid);

        // 3. P0-06（POSIX 真实运行中慢 pre-commit Hook 进程树取消闭环）
        if matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            let marker_path = hooks_dir.path().join("hook-started.flag");
            let hook_path = hooks_dir.path().join("pre-commit");
            let script = format!(
                "#!/bin/sh\necho 'running' > \"{}\"\nsleep 5\nexit 0\n",
                marker_path.display()
            );
            fs::write(&hook_path, script).expect("write slow pre-commit hook");
            set_executable_permissions(&hook_path).expect("chmod +x pre-commit hook");

            let live_op_id = "op-commit-live-cancel-r1".to_string();
            let repo_id_for_task = snap.repo_id.clone();
            let op_id_for_task = live_op_id.clone();
            let req_state = after_pre.state_version;
            let req_index = after_pre.index_version;

            let started_at = Instant::now();
            let commit_task = tokio::spawn(async move {
                commands::repo_commit(CommitRequest {
                    repo_id: repo_id_for_task,
                    subject: "feat: slow hook to be cancelled".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: op_id_for_task,
                    expected_state_version: req_state,
                    expected_index_version: req_index,
                })
                .await
            });

            // 等待真实 Hook 进程启动并落盘标记
            let wait_deadline = Instant::now() + Duration::from_secs(3);
            while !marker_path.exists() {
                assert!(
                    Instant::now() < wait_deadline,
                    "timed out waiting for slow pre-commit hook to start"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(active_operation_count() >= 1);

            // 跨仓归属校验：用其他 repoId 取消必须返回 InvalidInput 且不误杀
            let wrong_repo_err = commands::action_dispatch(
                format!("operation.cancel:{live_op_id}"),
                Some("repo-foreign-mismatch".to_string()),
            )
            .await
            .expect_err("cross-repo operation.cancel must be rejected");
            assert_eq!(wrong_repo_err.code, AppErrorCode::InvalidInput);

            // 正确 repoId 下发取消：必须真正中止底层 git commit 进程树
            commands::action_dispatch(
                format!("operation.cancel:{live_op_id}"),
                Some(snap.repo_id.clone()),
            )
            .await
            .expect("operation.cancel for active commit must succeed");

            let commit_err = commit_task
                .await
                .expect("join cancelled commit task")
                .expect_err("in-flight cancelled commit must return Cancelled");
            assert_eq!(commit_err.code, AppErrorCode::Cancelled);
            assert!(
                started_at.elapsed() < Duration::from_secs(4),
                "commit cancellation must terminate hook process promptly instead of waiting 5s"
            );

            let after_live = commands::repo_get_snapshot(snap.repo_id.clone())
                .await
                .expect("snapshot after live cancel");
            assert_eq!(after_live.head_oid, after_pre.head_oid);
            assert_eq!(active_operation_count(), 0);
        }

        assert!(guard.close_async().await);
    });
}

#[test]
fn wave_10e_r1_p1_02_and_p1_03_svg_dtd_animations_and_linear_budget() {
    let repo = FixtureRepo::normal_repo(2026_1014);

    let many_elements = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">{}</svg>"##,
        "<rect width=\"1\" height=\"1\"/>".repeat(20_050)
    );
    let many_styles = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">{}</svg>"##,
        "<style>.a{fill:#000}</style>".repeat(260)
    );
    // 构造长串未闭合 `&` 实体载荷测试线性扫描（P1-03），附带恶意脚本确保仍快速完整扫描并拦截
    let entity_stress = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" data-pad="{}"><script>x()</script></svg>"##,
        "&amp".repeat(20_000)
    );

    let cases: Vec<(&str, String)> = vec![
        (
            "svg/external_doctype_no_entity.svg",
            r##"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://evil.example/svg11.dtd"><svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64"/></svg>"##.to_string(),
        ),
        (
            "svg/animate_smil.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64"><animate attributeName="x" from="0" to="10" dur="1s"/></rect></svg>"##.to_string(),
        ),
        (
            "svg/set_smil.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><set attributeName="href" to="https://evil.example"/></svg>"##.to_string(),
        ),
        (
            "svg/animate_transform.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="10" height="10"><animateTransform attributeName="transform" type="rotate" from="0" to="360" dur="1s"/></rect></svg>"##.to_string(),
        ),
        (
            "svg/animate_motion.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><circle r="4"><animateMotion path="M0,0 L10,10" dur="1s"/></circle></svg>"##.to_string(),
        ),
        (
            "svg/foreign_object.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><foreignObject width="64" height="64"><div>hi</div></foreignObject></svg>"##.to_string(),
        ),
        (
            "svg/fe_image.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><filter id="f"><feImage href="#x"/></filter></svg>"##.to_string(),
        ),
        (
            "svg/css_escaped_url.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><style>.x{background:\75rl(https://evil.example/p.png)}</style><rect width="64" height="64"/></svg>"##.to_string(),
        ),
        (
            "svg/xml_base.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" xml:base="https://evil.example/" width="64" height="64"><rect width="64" height="64"/></svg>"##.to_string(),
        ),
        (
            "svg/data_uri.svg",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><image href="data:image/png;base64,AAAA" width="64" height="64"/></svg>"##.to_string(),
        ),
        ("svg/element_budget_exceeded.svg", many_elements),
        ("svg/style_budget_exceeded.svg", many_styles),
        ("svg/entity_linear_stress.svg", entity_stress),
    ];

    for (path, content) in &cases {
        repo.try_write_repo_file(path, content.as_bytes())
            .expect("write svg security case");
    }

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open svg r1 security repo");

        let started = Instant::now();
        for (path, _) in &cases {
            let diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    path,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-{path}"),
                ),
            )
            .await
            .expect("blocked svg should return diagnostic image diff");

            assert_eq!(diff.kind, DiffKind::Image, "case {path}");
            let diag = diff
                .content_text
                .as_deref()
                .expect("blocked svg must carry diagnostic");
            assert!(
                diag.contains("security policy"),
                "expected security policy diagnostic for {path}, got: {diag}"
            );
            let side = diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("svg side metadata");
            assert!(
                side.preview_handle.is_none(),
                "disallowed SVG {path} must not receive preview_handle"
            );
            assert_eq!((side.width, side.height), (64, 64), "dims for {path}");
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "linear SVG security audit must complete promptly without quadratic blowup"
        );
    });
}

#[test]
fn wave_10e_r1_p1_04_and_p1_05_decode_budget_and_malformed_image_headers() {
    let repo = FixtureRepo::normal_repo(2026_1015);

    // P1-04：小体积解码炸弹（20000x20000 PNG，65 条目 ICO，1025 帧 GIF）
    let giant_dim = MAX_IMAGE_DECODE_DIMENSION + 3_616;
    repo.try_write_repo_file(
        "budget/bomb_png.png",
        &make_valid_png_header(giant_dim, giant_dim),
    )
    .expect("write bomb_png.png");

    let ico_65_entries: Vec<(u8, u8)> = vec![(16, 16); 65];
    repo.try_write_repo_file(
        "budget/too_many_ico.ico",
        &make_ico_with_raw_dims(&ico_65_entries),
    )
    .expect("write too_many_ico.ico");

    let mut gif_1025_frames = Vec::with_capacity(16 * 1025 + 32);
    gif_1025_frames.extend_from_slice(b"GIF89a");
    gif_1025_frames.extend_from_slice(&4u16.to_le_bytes());
    gif_1025_frames.extend_from_slice(&4u16.to_le_bytes());
    gif_1025_frames.extend_from_slice(&[0x00, 0x00, 0x00]);
    for _ in 0..1025 {
        gif_1025_frames.push(0x2C);
        gif_1025_frames.extend_from_slice(&0u16.to_le_bytes());
        gif_1025_frames.extend_from_slice(&0u16.to_le_bytes());
        gif_1025_frames.extend_from_slice(&4u16.to_le_bytes());
        gif_1025_frames.extend_from_slice(&4u16.to_le_bytes());
        gif_1025_frames.push(0x00); // no local color table
        gif_1025_frames.push(0x02); // LZW min code size
        gif_1025_frames.push(0x00); // empty sub-block terminator
    }
    gif_1025_frames.push(0x3B);
    repo.try_write_repo_file("budget/too_many_frames.gif", &gif_1025_frames)
        .expect("write too_many_frames.gif");

    // P1-05：截断与自相矛盾图片头
    // 1. 截断 PNG（仅到 IHDR，缺失 IEND）
    let mut trunc_png = make_valid_png_header(16, 16);
    trunc_png.truncate(33);
    repo.try_write_repo_file("malformed/trunc_no_iend.png", &trunc_png)
        .expect("write trunc_no_iend.png");

    // 2. JPEG SOF 段长与组件表矛盾（声明 3 组件需 17 字节，但 seg_len 仅写 11）
    let bad_jpeg_sof: Vec<u8> = vec![
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 8, 0x00, 0x10, 0x00, 0x10, 3, 1, 0x11, 0, 0xFF, 0xD9,
    ];
    repo.try_write_repo_file("malformed/bad_sof_comp.jpg", &bad_jpeg_sof)
        .expect("write bad_sof_comp.jpg");

    // 3. WebP RIFF 声明长度大于实际字节长度（截断）
    let mut trunc_webp = make_vp8_lossy_webp(32, 32);
    trunc_webp[4..8].copy_from_slice(&500u32.to_le_bytes());
    repo.try_write_repo_file("malformed/trunc_riff.webp", &trunc_webp)
        .expect("write trunc_riff.webp");

    // 4. GIF 缺少 0x3B Trailer
    let mut trunc_gif = make_gif87a(12, 12);
    trunc_gif.pop();
    repo.try_write_repo_file("malformed/no_trailer.gif", &trunc_gif)
        .expect("write no_trailer.gif");

    // 5. ICO 条目偏移越界截断
    let mut trunc_ico = make_ico_with_raw_dims(&[(16, 16)]);
    trunc_ico.truncate(22);
    repo.try_write_repo_file("malformed/trunc_entry.ico", &trunc_ico)
        .expect("write trunc_entry.ico");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open budget/malformed repo");

        for path in [
            "budget/bomb_png.png",
            "budget/too_many_ico.ico",
            "budget/too_many_frames.gif",
        ] {
            let diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    path,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-{path}"),
                ),
            )
            .await
            .expect("budget-exceeded image must return summary");
            assert_eq!(diff.kind, DiffKind::Image, "budget {path}");
            assert!(diff.summary_only, "budget {path} must be summary_only");
            assert_eq!(diff.truncated_reasons, vec![DiffTruncatedReason::MaxBytes]);
            let side = diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("budget side metadata");
            assert!(
                side.preview_handle.is_none(),
                "budget-exceeded {path} must disable preview_handle"
            );
            assert!(side.width > 0 && side.height > 0);
        }

        for path in [
            "malformed/trunc_no_iend.png",
            "malformed/bad_sof_comp.jpg",
            "malformed/trunc_riff.webp",
            "malformed/no_trailer.gif",
            "malformed/trunc_entry.ico",
        ] {
            let diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    path,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-{path}"),
                ),
            )
            .await
            .expect("malformed header must degrade safely");
            assert_eq!(diff.kind, DiffKind::Image, "malformed {path}");
            assert!(diff.content_text.is_some());
            let side = diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("malformed side metadata");
            assert!(
                side.preview_handle.is_none(),
                "malformed {path} must disable preview_handle"
            );
            assert_eq!((side.width, side.height), (0, 0), "malformed {path}");
        }
    });
}

#[test]
fn wave_10e_r1_p1_06_tracked_oversized_svg_precheck_avoids_text_diff() {
    let repo = FixtureRepo::normal_repo(2026_1016);
    let head_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="240"><rect width="320" height="240"/></svg>"##;
    repo.try_write_repo_file("assets/giant_tracked.svg", head_svg.as_bytes())
        .expect("write initial tracked svg");
    run_fixture_git_ok(&repo, &["add", "assets/giant_tracked.svg"]);
    run_fixture_git_ok(&repo, &["commit", "-m", "chore: seed tracked svg"]);

    // 构造 > 10 MiB 文本型 SVG 并暂存，验证前置图片分流跳过巨型文本 diff
    let prefix = r##"<svg xmlns="http://www.w3.org/2000/svg" width="640" height="480"><!--"##;
    let suffix = r##"--><rect width="640" height="480"/></svg>"##;
    let pad_len = (MAX_IMAGE_PREVIEW_BYTES as usize) + 2048 - prefix.len() - suffix.len();
    let mut giant_svg = Vec::with_capacity(prefix.len() + pad_len + suffix.len());
    giant_svg.extend_from_slice(prefix.as_bytes());
    giant_svg.resize(prefix.len() + pad_len, b'A');
    giant_svg.extend_from_slice(suffix.as_bytes());
    repo.try_write_repo_file("assets/giant_tracked.svg", &giant_svg)
        .expect("write giant tracked svg");
    run_fixture_git_ok(&repo, &["add", "assets/giant_tracked.svg"]);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open giant svg repo");

        let diff = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/giant_tracked.svg",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-giant-tracked-svg",
            ),
        )
        .await
        .expect("oversized tracked SVG must return bounded image summary");

        assert_eq!(diff.kind, DiffKind::Image);
        assert!(diff.summary_only);
        assert_eq!(diff.truncated_reasons, vec![DiffTruncatedReason::MaxBytes]);
        let img = diff.image_diff.as_ref().expect("image_diff");
        let old_side = img.old_side.as_ref().expect("old_side");
        let new_side = img.new_side.as_ref().expect("new_side");
        assert_eq!((old_side.width, old_side.height), (320, 240));
        assert!(old_side.preview_handle.is_some());
        assert_eq!((new_side.width, new_side.height), (640, 480));
        assert_eq!(new_side.byte_size, giant_svg.len() as u64);
        assert!(new_side.preview_handle.is_none());

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

#[test]
fn wave_10e_r1_p1_07_and_p1_08_lease_isolation_and_live_version_invalidation() {
    let repo = FixtureRepo::normal_repo(2026_1017);
    let png_bytes = make_valid_png_header(32, 24);
    repo.try_write_repo_file("assets/lease_test.png", &png_bytes)
        .expect("write lease_test.png");
    run_fixture_git_ok(&repo, &["add", "assets/lease_test.png"]);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap_v1) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open lease test repo");

        // 连续两次消费同一缓存图片，必须签发两个独立租约句柄（P1-08）
        let diff_a = read_file_diff(
            &handle,
            build_diff_req(
                &snap_v1.repo_id,
                "assets/lease_test.png",
                DiffBasis::Staged,
                snap_v1.state_version,
                snap_v1.index_version,
                "req-lease-a",
            ),
        )
        .await
        .expect("read diff A");
        let diff_b = read_file_diff(
            &handle,
            build_diff_req(
                &snap_v1.repo_id,
                "assets/lease_test.png",
                DiffBasis::Staged,
                snap_v1.state_version,
                snap_v1.index_version,
                "req-lease-b",
            ),
        )
        .await
        .expect("read diff B");

        let handle_a = diff_a
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .and_then(|s| s.preview_handle.clone())
            .expect("lease handle A");
        let handle_b = diff_b
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .and_then(|s| s.preview_handle.clone())
            .expect("lease handle B");
        assert_ne!(
            handle_a, handle_b,
            "separate consumers must receive isolated preview lease handles"
        );

        // 释放租约 A 后，A 失效但租约 B 仍可解析完整原始字节
        assert!(release_image_preview_handle(&handle_a));
        let err_a = resolve_image_preview_handle(
            &handle_a,
            &snap_v1.repo_id,
            snap_v1.state_version,
            snap_v1.index_version,
        )
        .expect_err("released lease A must fail");
        assert_eq!(err_a.code, AppErrorCode::StaleState);

        let payload_b = resolve_image_preview_handle(
            &handle_b,
            &snap_v1.repo_id,
            snap_v1.state_version,
            snap_v1.index_version,
        )
        .expect("lease B must remain valid after lease A is released");
        assert_eq!(payload_b.bytes, png_bytes);

        // P1-07：仓库状态升至 v2 后，即便调用方仍传旧 v1 参数解析租约 B 也必须被实时仓库版本拒绝
        repo.try_write_repo_file("other_change.txt", b"bump state version\n")
            .expect("write other_change.txt");
        let snap_v2 = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh snapshot to v2");
        assert!(snap_v2.state_version > snap_v1.state_version);

        let stale_with_old_args = resolve_image_preview_handle(
            &handle_b,
            &snap_v1.repo_id,
            snap_v1.state_version,
            snap_v1.index_version,
        )
        .expect_err("handle from v1 must fail once live repository advanced to v2");
        assert_eq!(stale_with_old_args.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_with_old_args.latest_state_version,
            Some(snap_v2.state_version)
        );
    });
}

#[test]
fn wave_10e_r1_p1_09_ignore_whitespace_preserves_text_for_mixed_mode_and_rename() {
    let repo = FixtureRepo::normal_repo(2026_1018);
    repo.try_write_repo_file("scripts/mixed_mode.sh", b"#!/bin/sh\necho hi\n")
        .expect("write mixed_mode.sh");
    repo.try_write_repo_file("docs/mixed_rename_old.txt", b"alpha\n  beta\ngamma\n")
        .expect("write mixed_rename_old.txt");
    repo.try_write_repo_file("scripts/pure_mode.sh", b"#!/bin/sh\necho pure\n")
        .expect("write pure_mode.sh");
    repo.try_write_repo_file("docs/pure_rename_old.txt", b"unchanged content\n")
        .expect("write pure_rename_old.txt");
    run_fixture_git_ok(
        &repo,
        &[
            "add",
            "scripts/mixed_mode.sh",
            "docs/mixed_rename_old.txt",
            "scripts/pure_mode.sh",
            "docs/pure_rename_old.txt",
        ],
    );
    run_fixture_git_ok(&repo, &["commit", "-m", "chore: seed p1-09 fixtures"]);

    // 1. 混合 mode + 缩进空白修改（暂存）
    repo.try_write_repo_file("scripts/mixed_mode.sh", b"#!/bin/sh\n    echo hi\n")
        .expect("update mixed_mode.sh indent");
    run_fixture_git_ok(&repo, &["add", "scripts/mixed_mode.sh"]);
    run_fixture_git_ok(
        &repo,
        &["update-index", "--chmod=+x", "scripts/mixed_mode.sh"],
    );

    // 2. 混合 rename + 缩进空白修改（暂存）
    run_fixture_git_ok(
        &repo,
        &[
            "mv",
            "docs/mixed_rename_old.txt",
            "docs/mixed_rename_new.txt",
        ],
    );
    repo.try_write_repo_file("docs/mixed_rename_new.txt", b"alpha\n      beta\ngamma\n")
        .expect("update mixed_rename_new.txt indent");
    run_fixture_git_ok(&repo, &["add", "docs/mixed_rename_new.txt"]);

    // 3. 纯 mode（暂存）与纯 rename（暂存）对照组
    run_fixture_git_ok(
        &repo,
        &["update-index", "--chmod=+x", "scripts/pure_mode.sh"],
    );
    run_fixture_git_ok(
        &repo,
        &["mv", "docs/pure_rename_old.txt", "docs/pure_rename_new.txt"],
    );

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open p1-09 repo");

        let make_ignore_ws_req = |path: &str, req_id: &str| DiffRequest {
            repo_id: snap.repo_id.clone(),
            repo_path: path.to_string(),
            basis: DiffBasis::Staged,
            ignore_whitespace: true,
            state_version: snap.state_version,
            index_version: snap.index_version,
            request_id: Some(req_id.to_string()),
            hunk_index: None,
            chunk_index: None,
            commit_oid: None,
            parent_oid: None,
        };

        let mixed_mode = read_file_diff(
            &handle,
            make_ignore_ws_req("scripts/mixed_mode.sh", "req-mixed-mode-ws"),
        )
        .await
        .expect("read mixed mode + whitespace diff");
        assert_eq!(
            mixed_mode.kind,
            DiffKind::Text,
            "mode + whitespace change under -w must not be misclassified as ModeOnly"
        );
        assert_eq!(mixed_mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(mixed_mode.new_mode.as_deref(), Some("100755"));

        let mixed_rename = read_file_diff(
            &handle,
            make_ignore_ws_req("docs/mixed_rename_new.txt", "req-mixed-rename-ws"),
        )
        .await
        .expect("read mixed rename + whitespace diff");
        assert_eq!(
            mixed_rename.kind,
            DiffKind::Text,
            "rename + whitespace change under -w must not be misclassified as RenameOnly"
        );
        assert_eq!(
            mixed_rename.old_path.as_deref(),
            Some("docs/mixed_rename_old.txt")
        );
        assert_eq!(
            mixed_rename.new_path.as_deref(),
            Some("docs/mixed_rename_new.txt")
        );

        let pure_mode = read_file_diff(
            &handle,
            make_ignore_ws_req("scripts/pure_mode.sh", "req-pure-mode-ws"),
        )
        .await
        .expect("read pure mode under -w");
        assert_eq!(pure_mode.kind, DiffKind::ModeOnly);

        let pure_rename = read_file_diff(
            &handle,
            make_ignore_ws_req("docs/pure_rename_new.txt", "req-pure-rename-ws"),
        )
        .await
        .expect("read pure rename under -w");
        assert_eq!(pure_rename.kind, DiffKind::RenameOnly);
    });
}

#[test]
fn wave_10e_r1_p1_10_and_p1_11_object_read_failure_and_non_utf8_image_path() {
    let repo = FixtureRepo::normal_repo(2026_1019);
    let old_png = make_valid_png_header(12, 10);
    let new_png = make_valid_png_header(24, 20);

    // P1-11 样本：HEAD 与 Index 两版 PNG，稍后删除 HEAD 松散对象模拟读取失败
    repo.try_write_repo_file("assets/corrupt_obj.png", &old_png)
        .expect("write corrupt_obj.png v1");
    run_fixture_git_ok(&repo, &["add", "assets/corrupt_obj.png"]);
    run_fixture_git_ok(&repo, &["commit", "-m", "chore: seed corrupt_obj.png"]);

    let old_blob_oid = String::from_utf8(
        run_fixture_git_ok(&repo, &["rev-parse", "HEAD:assets/corrupt_obj.png"]).stdout,
    )
    .expect("utf8 oid")
    .trim()
    .to_string();

    // P1-10 样本：在 POSIX 平台通过 Git 纯对象/索引命令构造含原始非 UTF-8 字节 `[0xFF, 0xFE]` 路径的 Staged PNG 双侧
    let raw_non_utf8_path: &[u8] = b"assets/non_utf8_\xff\xfe.png";
    let encoded_non_utf8 = encode_repo_path_bytes(raw_non_utf8_path);
    let non_utf8_ready = if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        let png_v1 = make_valid_png_header(10, 14);
        let png_v2 = make_valid_png_header(18, 22);
        let oid_v1 = {
            let mut child = repo
                .git_command(&["hash-object", "-w", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("spawn hash-object v1");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(&png_v1)
                .expect("write png_v1");
            let out = child.wait_with_output().expect("wait hash-object v1");
            assert!(out.status.success());
            String::from_utf8(out.stdout)
                .expect("oid")
                .trim()
                .to_string()
        };
        let oid_v2 = {
            let mut child = repo
                .git_command(&["hash-object", "-w", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("spawn hash-object v2");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(&png_v2)
                .expect("write png_v2");
            let out = child.wait_with_output().expect("wait hash-object v2");
            assert!(out.status.success());
            String::from_utf8(out.stdout)
                .expect("oid")
                .trim()
                .to_string()
        };

        // 先写入 v1 到 Index 并提交为 HEAD，再写入 v2 到 Index（仅测 Staged 路径无工作区 APFS 编码限制）
        let write_index_entry = |oid: &str| {
            let mut rec = Vec::new();
            rec.extend_from_slice(format!("100644 {oid} 0\t").as_bytes());
            rec.extend_from_slice(raw_non_utf8_path);
            rec.push(0);
            let mut child = repo
                .git_command(&["update-index", "-z", "--index-info"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn update-index");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(&rec)
                .expect("write index-info");
            let out = child.wait_with_output().expect("wait update-index");
            assert!(
                out.status.success(),
                "update-index failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        write_index_entry(&oid_v1);
        run_fixture_git_ok(&repo, &["commit", "-m", "chore: commit non-utf8 png v1"]);
        write_index_entry(&oid_v2);
        true
    } else {
        false
    };

    // 在全部 HEAD 提交完成后再将 corrupt_obj.png v2 暂存到 Index，确保 HEAD 仍严格保留 old_blob_oid
    repo.try_write_repo_file("assets/corrupt_obj.png", &new_png)
        .expect("write corrupt_obj.png v2");
    run_fixture_git_ok(&repo, &["add", "assets/corrupt_obj.png"]);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open p1-10/p1-11 repo");

        // 1. P1-10：非 UTF-8 原始字节路径 Staged 图片 Diff 必须完整读取 HEAD 与 Index 双侧
        if non_utf8_ready {
            let raw_diff = read_file_diff(
                &handle,
                build_diff_req(
                    &snap.repo_id,
                    &encoded_non_utf8,
                    DiffBasis::Staged,
                    snap.state_version,
                    snap.index_version,
                    "req-non-utf8-png",
                ),
            )
            .await
            .expect("non-UTF-8 staged PNG diff must succeed");
            assert_eq!(raw_diff.kind, DiffKind::Image);
            let img = raw_diff.image_diff.as_ref().expect("image_diff");
            let old_s = img.old_side.as_ref().expect("non-UTF-8 old_side");
            let new_s = img.new_side.as_ref().expect("non-UTF-8 new_side");
            assert_eq!((old_s.width, old_s.height), (10, 14));
            assert_eq!((new_s.width, new_s.height), (18, 22));
            assert!(old_s.preview_handle.is_some());
            assert!(new_s.preview_handle.is_some());
        }

        // 2. P1-11：删除 HEAD 松散 blob 对象后读取 Staged Diff，必须返回明确结构化错误而非静默伪装成缺旧侧
        let loose_obj_path = repo
            .path()
            .join(".git")
            .join("objects")
            .join(&old_blob_oid[..2])
            .join(&old_blob_oid[2..]);
        assert!(
            loose_obj_path.is_file(),
            "expected loose blob object at {}",
            loose_obj_path.display()
        );
        fs::remove_file(&loose_obj_path).expect("remove loose blob to simulate object corruption");

        let corrupt_err = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/corrupt_obj.png",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-corrupt-git-object",
            ),
        )
        .await
        .expect_err("unreadable existing git blob must return structured error, not Ok(None)");
        assert_eq!(corrupt_err.code, AppErrorCode::GitCliFailed);
        assert_eq!(
            corrupt_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("git_object_read_failed")
        );

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

#[test]
fn wave_10e_r1_p1_14_p1_15_p1_16_head_drift_channel_disconnect_and_repo_close() {
    let repo = FixtureRepo::normal_repo(2026_1020);
    // 构造两次提交以便外部执行 `git reset --soft HEAD~1` 仅移动 HEAD 而不改 Index
    repo.try_write_repo_file("src/second.rs", b"pub fn second() {}\n")
        .expect("write second.rs");
    run_fixture_git_ok(&repo, &["add", "src/second.rs"]);
    run_fixture_git_ok(&repo, &["commit", "-m", "feat: add second commit"]);
    repo.try_write_repo_file("src/third.rs", b"pub fn third() {}\n")
        .expect("write third.rs");
    run_fixture_git_ok(&repo, &["add", "src/third.rs"]);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for P1-14/15/16");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);

        // 1. P1-15：Channel/sink 返回发送失败时立即中止底层 SSE 连接并显式返回错误（绝不静默吞错）
        let hang_disconnect_script = SseScript::new()
            .push_chunk_str(&make_openai_sse_chunk("feat(disconnect): "), Duration::ZERO)
            .with_hang_after_chunks(true)
            .with_io_timeout(Duration::from_secs(5));
        let hang_close_script = SseScript::new()
            .push_chunk_str(&make_openai_sse_chunk("feat(close): "), Duration::ZERO)
            .with_hang_after_chunks(true)
            .with_io_timeout(Duration::from_secs(5));
        let server = MockSseServer::start_sequence(vec![hang_disconnect_script, hang_close_script])
            .expect("start MockSseServer for P1-15/16");
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-p1-14-15-16-key"),
                &server.url("/v1"),
            )
            .expect("seed key bound to local mock SSE endpoint");

        let client_cfg = AiClientConfig {
            base_url: server.url("/v1"),
            model: "gpt-4o-mini".to_string(),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 4_000,
            keychain_account: "default".to_string(),
            ..AiClientConfig::default()
        };

        let disconnect_seen = Arc::new(AtomicUsize::new(0));
        let disconnect_seen_cb = Arc::clone(&disconnect_seen);
        let disconnect_err = commands::ai_generate_commit_message_with_fallible_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "ai-r1-channel-drop".to_string(),
                operation_id: "op-r1-channel-drop".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &client_cfg,
            AiContextOptions::default(),
            &keychain,
            Some("main".to_string()),
            move |_frame| {
                disconnect_seen_cb.fetch_add(1, Ordering::SeqCst);
                Err("webview IPC channel closed".to_string())
            },
        )
        .await
        .expect_err("channel send failure must abort generation instead of silently succeeding");
        assert_eq!(disconnect_err.code, AppErrorCode::Cancelled);
        assert_eq!(
            disconnect_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("channel_disconnected")
        );
        assert_eq!(disconnect_seen.load(Ordering::SeqCst), 1);
        let dc_reason = server
            .wait_for_disconnect(0, Duration::from_secs(2))
            .expect("server must observe disconnect immediately after channel failure");
        assert!(matches!(
            dc_reason,
            DisconnectReason::ClientClosed | DisconnectReason::ClientReset
        ));
        assert!(!shared_ai_session_registry().contains("ai-r1-channel-drop"));

        // 2. P1-14：仅移动磁盘 HEAD（`git reset --soft HEAD~1`，index_version 不变）后用旧 base_oid 发起生成 -> StaleState 且零 HTTP
        run_fixture_git_ok(&repo, &["reset", "--soft", "HEAD~1"]);
        let before_reqs = server.recorded_requests().len();
        let drift_err = commands::ai_generate_commit_message_with_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "ai-r1-head-drift".to_string(),
                operation_id: "op-r1-head-drift".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 2,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &client_cfg,
            AiContextOptions::default(),
            &keychain,
            |_| {},
        )
        .await
        .expect_err("HEAD drift on disk with unchanged index_version must return StaleState");
        assert_eq!(drift_err.code, AppErrorCode::StaleState);
        assert_eq!(
            server.recorded_requests().len(),
            before_reqs,
            "HEAD drift must abort before sending HTTP request"
        );

        // 3. P1-16：刷新快照对齐最新 HEAD 后启动在途生成，调用 action_dispatch("repo.close") 自动取消该仓在途 AI 请求
        let refreshed = commands::repo_get_snapshot(snap.repo_id.clone())
            .await
            .expect("refresh snapshot after soft reset");
        let close_req_id = "ai-r1-repo-close-cancel".to_string();
        let delta_ready = Arc::new(AtomicBool::new(false));
        let delta_ready_cb = Arc::clone(&delta_ready);

        let task_repo_id = refreshed.repo_id.clone();
        let task_req_id = close_req_id.clone();
        let task_base = refreshed.head_oid.clone();
        let task_index_ver = refreshed.index_version;
        let gen_task = tokio::spawn(async move {
            commands::ai_generate_commit_message_with_sink(
                AiGenerateCommitRequest {
                    repo_id: task_repo_id,
                    request_id: task_req_id,
                    operation_id: "op-r1-repo-close".to_string(),
                    index_version: task_index_ver,
                    commit_mode: AiCommitMode::Normal,
                    base_oid: task_base,
                    draft_revision: 3,
                    config_version: None,
                    expected_base_url: None,
                    expected_model: None,
                },
                &client_cfg,
                AiContextOptions::default(),
                &keychain,
                move |frame| {
                    if matches!(frame, IpcStreamFrame::Delta { .. }) {
                        delta_ready_cb.store(true, Ordering::SeqCst);
                    }
                },
            )
            .await
        });

        let wait_deadline = Instant::now() + Duration::from_secs(3);
        while !delta_ready.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < wait_deadline,
                "timed out waiting for AI Delta before repo.close"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(active_ai_generation_count() >= 1);

        // 通过生产 action_dispatch("repo.close", Some(repo_id)) 关仓
        commands::action_dispatch("repo.close".to_string(), Some(refreshed.repo_id.clone()))
            .await
            .expect("repo.close via action_dispatch must succeed");

        let close_cancel_err = gen_task
            .await
            .expect("join repo.close cancelled task")
            .expect_err("closing repo must cancel in-flight AI generation for that repo");
        assert_eq!(close_cancel_err.code, AppErrorCode::Cancelled);
        let close_dc = server
            .wait_for_disconnect(1, Duration::from_secs(2))
            .expect("server must observe disconnect when repo closes");
        assert!(matches!(
            close_dc,
            DisconnectReason::ClientClosed | DisconnectReason::ClientReset
        ));
        assert!(!shared_ai_session_registry().contains(&close_req_id));

        // 仓库已由 repo.close 关闭，幂等收尾
        let _ = guard.close_async().await;
    });
}

#[test]
fn wave_10e_r1_p1_18_backend_redaction_covers_env_vars_custom_headers_and_nested_details() {
    let raw = concat!(
        "OPENAI_API_KEY=sk-proj-secretEnvVal9988 ",
        "GITHUB_TOKEN=ghp_1234567890abcdef1234567890 ",
        "AWS_SECRET_ACCESS_KEY=\"aws_secret_val_77\" ",
        "Authorization: Bearer tok_bearer_secret_11\n",
        "X-API-Key: custom_api_key_secret_22\n",
        "X-Auth-Token: custom_auth_tok_33\n",
        "Proxy-Authorization: Basic dXNlcjpwYXNz\n",
        "endpoint=https://alice:p@ssw0rd@api.example.com/v1 ",
        "tokenizer=cl100k_base token_count=42"
    );
    let clean = sanitize_diagnostic(raw);
    for leaked in [
        "sk-proj-secretEnvVal9988",
        "ghp_1234567890abcdef1234567890",
        "aws_secret_val_77",
        "tok_bearer_secret_11",
        "custom_api_key_secret_22",
        "custom_auth_tok_33",
        "dXNlcjpwYXNz",
        "p@ssw0rd",
    ] {
        assert!(
            !clean.contains(leaked),
            "sensitive value {leaked:?} leaked in sanitized output: {clean}"
        );
    }
    assert!(clean.contains("tokenizer=cl100k_base"));
    assert!(clean.contains("token_count=42"));

    let err = AppError::io_error("upstream error OPENAI_API_KEY=sk-top-secret-abc")
        .with_sanitized_details(json!({
            "headers": {
                "X-API-Key": "secret_header_value_xyz",
                "x_custom_secret": "raw_nested_secret"
            },
            "trace": "failed with GITHUB_TOKEN=ghp_nested_tok_999"
        }))
        .sanitize();
    let serialized = serde_json::to_string(&err).expect("serialize sanitized AppError");
    for leaked in [
        "sk-top-secret-abc",
        "secret_header_value_xyz",
        "raw_nested_secret",
        "ghp_nested_tok_999",
    ] {
        assert!(
            !serialized.contains(leaked),
            "nested AppError leaked {leaked:?}: {serialized}"
        );
    }
}

#[test]
fn wave_10e_r1_p2_06_ico_three_distinct_sizes_and_four_sides_byte_exact() {
    let repo = FixtureRepo::normal_repo(2026_1021);

    // 三套不同尺寸与载荷的 ICO：HEAD(16x16) -> Index(16x16 + 32x32) -> Worktree(16x16 + 32x32 + 48x48)
    let head_ico = make_ico_with_raw_dims(&[(16, 16)]);
    let index_ico = make_ico_with_raw_dims(&[(16, 16), (32, 32)]);
    let worktree_ico = make_ico_with_raw_dims(&[(16, 16), (32, 32), (48, 48)]);

    repo.try_write_repo_file("assets/app_icon.ico", &head_ico)
        .expect("write head ico");
    run_fixture_git_ok(&repo, &["add", "assets/app_icon.ico"]);
    run_fixture_git_ok(&repo, &["commit", "-m", "chore: commit 16x16 ico"]);

    repo.try_write_repo_file("assets/app_icon.ico", &index_ico)
        .expect("write index ico");
    run_fixture_git_ok(&repo, &["add", "assets/app_icon.ico"]);

    repo.try_write_repo_file("assets/app_icon.ico", &worktree_ico)
        .expect("write worktree ico");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open p2-06 ico repo");

        let staged = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/app_icon.ico",
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "req-ico-p2-06-staged",
            ),
        )
        .await
        .expect("read staged ico diff");
        assert_eq!(staged.kind, DiffKind::Image);
        let staged_meta = staged.image_diff.as_ref().expect("staged image_diff");
        let s_old = staged_meta.old_side.as_ref().expect("staged old_side");
        let s_new = staged_meta.new_side.as_ref().expect("staged new_side");
        assert_eq!((s_old.width, s_old.height), (16, 16));
        assert_eq!((s_new.width, s_new.height), (32, 32));
        assert_eq!(s_old.byte_size, head_ico.len() as u64);
        assert_eq!(s_new.byte_size, index_ico.len() as u64);

        let unstaged = read_file_diff(
            &handle,
            build_diff_req(
                &snap.repo_id,
                "assets/app_icon.ico",
                DiffBasis::Unstaged,
                snap.state_version,
                snap.index_version,
                "req-ico-p2-06-unstaged",
            ),
        )
        .await
        .expect("read unstaged ico diff");
        assert_eq!(unstaged.kind, DiffKind::Image);
        let unstaged_meta = unstaged.image_diff.as_ref().expect("unstaged image_diff");
        let u_old = unstaged_meta.old_side.as_ref().expect("unstaged old_side");
        let u_new = unstaged_meta.new_side.as_ref().expect("unstaged new_side");
        assert_eq!((u_old.width, u_old.height), (32, 32));
        assert_eq!((u_new.width, u_new.height), (48, 48));
        assert_eq!(u_old.byte_size, index_ico.len() as u64);
        assert_eq!(u_new.byte_size, worktree_ico.len() as u64);
        assert_eq!(u_old.fingerprint, s_new.fingerprint);

        // 全部四侧（Staged HEAD / Staged Index / Unstaged Index / Unstaged Worktree）独立解析句柄并逐字节精确比对
        let h_s_old = s_old
            .preview_handle
            .as_deref()
            .expect("staged old preview_handle");
        let h_s_new = s_new
            .preview_handle
            .as_deref()
            .expect("staged new preview_handle");
        let h_u_old = u_old
            .preview_handle
            .as_deref()
            .expect("unstaged old preview_handle");
        let h_u_new = u_new
            .preview_handle
            .as_deref()
            .expect("unstaged new preview_handle");

        assert_ne!(h_s_old, h_s_new);
        assert_ne!(h_s_new, h_u_old);
        assert_ne!(h_u_old, h_u_new);

        let p_s_old = resolve_image_preview_handle(
            h_s_old,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect("resolve staged HEAD ico");
        let p_s_new = resolve_image_preview_handle(
            h_s_new,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect("resolve staged Index ico");
        let p_u_old = resolve_image_preview_handle(
            h_u_old,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect("resolve unstaged Index ico");
        let p_u_new = resolve_image_preview_handle(
            h_u_new,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect("resolve unstaged Worktree ico");

        assert_eq!(p_s_old.bytes, head_ico);
        assert_eq!(p_s_new.bytes, index_ico);
        assert_eq!(p_u_old.bytes, index_ico);
        assert_eq!(p_u_new.bytes, worktree_ico);
        for payload in [&p_s_old, &p_s_new, &p_u_old, &p_u_new] {
            assert_eq!(payload.mime_type, "image/x-icon");
            assert_eq!(payload.format, "ico");
        }

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

#[test]
fn wave_10e_r2_p0_01_endpoint_binding_guard_and_zero_read_status_blocks_default_endpoint() {
    let repo = FixtureRepo::normal_repo(2026_1022);
    repo.try_write_repo_file(
        "src/private_code.rs",
        b"pub const PRIVATE_GUARD_SECRET_DIFF: &str = \"internal-corp-only\";\n",
    )
    .expect("write src/private_code.rs");
    run_fixture_git_ok(&repo, &["add", "src/private_code.rs"]);

    let tmp_meta = ExclusiveTempDir::new("turret-10e-r2-p0-01-meta").expect("create meta temp dir");
    let meta_dir = tmp_meta.path().join("app-data");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let _cfg_lock = ai_config_test_lock().lock().await;
        clear_ai_runtime_config();
        let _reset_guard = AiRuntimeConfigResetGuard;

        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for R2-NEW-P0-01 test");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        let private_server = MockSseServer::start_sequence(vec![SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("feat(private): generated strictly on bound endpoint\n"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO)])
        .expect("start private mock SSE server");

        let default_fallback_server = MockSseServer::start_sequence(vec![SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("feat(default): allowed only after explicit re-save\n"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO)])
        .expect("start default fallback mock SSE server");

        let private_url = private_server.url("/v1");
        let fallback_url = default_fallback_server.url("/v1");
        let expected_private_fp =
            normalize_endpoint_fingerprint(&private_url).expect("normalize private endpoint");

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            &meta_dir,
        );

        // 1. 首次配置私有端点并保存密钥，绑定规范化端点指纹到非敏感元数据（全程 0 次读取系统密钥）
        let base_ver = get_confirmed_ai_config_version();
        let v1 = base_ver + 1;
        let v2 = base_ver + 2;
        let v3 = base_ver + 3;
        let v4 = base_ver + 4;
        let v5 = base_ver + 5;

        commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": v1,
                    "baseUrl": private_url,
                    "model": "corp-private-model"
                })
            ),
            None,
        )
        .await
        .expect("sync private endpoint v1");

        handle_ai_secret_set_with_keychain(
            &json!({ "apiKey": "sk-corp-private-only-secret-9988" }).to_string(),
            &keychain,
        )
        .expect("save API key bound to confirmed private active endpoint");

        let status_before_restart = handle_ai_secret_status_with_keychain(&keychain)
            .expect("status query before restart must succeed");
        assert_eq!(status_before_restart["configured"], json!(true));
        assert_eq!(status_before_restart["hasBoundEndpoint"], json!(true));
        assert_eq!(
            status_before_restart["boundEndpointFingerprint"],
            json!(expected_private_fp)
        );
        assert_eq!(
            backend.get_calls(),
            0,
            "status query must make 0 OS keychain get_secret calls"
        );

        // 2. 模拟应用重启：新建 KeychainManager 指向同一非敏感元数据目录，启动/打开设置页严格 0 次 get_secret()
        let restarted_keychain = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            &meta_dir,
        );
        let status_after_restart = handle_ai_secret_status_with_keychain(&restarted_keychain)
            .expect("restarted status query must restore metadata with zero keychain reads");
        assert_eq!(status_after_restart["configured"], json!(true));
        assert_eq!(status_after_restart["hasBoundEndpoint"], json!(true));
        assert_eq!(
            status_after_restart["boundEndpointFingerprint"],
            json!(expected_private_fp)
        );
        assert_eq!(
            backend.get_calls(),
            0,
            "restart + opening settings must perform strictly 0 OS keychain get_secret calls"
        );

        // 3. 模拟重启后设置恢复失败回落至未确认默认/替身端点（未重新保存密钥）：后端硬护栏必须直接拒绝生成
        commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": v2,
                    "baseUrl": fallback_url,
                    "model": "gpt-4o-mini"
                })
            ),
            None,
        )
        .await
        .expect("sync fallback endpoint v2");

        let mismatch_local_err =
            commands::ai_generate_commit_message_production_with_keychain_and_window(
                AiGenerateCommitRequest {
                    repo_id: snap.repo_id.clone(),
                    request_id: "r2-p0-01-mismatch-local".to_string(),
                    operation_id: "op-r2-p0-01-mismatch-local".to_string(),
                    index_version: snap.index_version,
                    commit_mode: AiCommitMode::Normal,
                    base_oid: snap.head_oid.clone(),
                    draft_revision: 1,
                    config_version: Some(v2),
                    expected_base_url: Some(fallback_url.clone()),
                    expected_model: Some("gpt-4o-mini".to_string()),
                },
                &restarted_keychain,
                Some("main".to_string()),
                |_| Ok(()),
            )
            .await
            .expect_err("generation to endpoint mismatched with key binding must be rejected");
        assert_eq!(mismatch_local_err.code, AppErrorCode::AuthFailed);
        assert_eq!(
            mismatch_local_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("ai_endpoint_binding_mismatch")
        );
        assert_eq!(
            backend.get_calls(),
            0,
            "endpoint mismatch rejection must happen before reading OS keychain"
        );
        assert!(
            default_fallback_server.recorded_requests().is_empty(),
            "default fallback endpoint must receive 0 HTTP requests on binding mismatch"
        );

        // 同步到官方默认 https://api.openai.com/v1 同样在密钥读取与网络前即刻拦截
        commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": v3,
                    "baseUrl": "https://api.openai.com/v1",
                    "model": "gpt-4o-mini"
                })
            ),
            None,
        )
        .await
        .expect("sync default openai endpoint v3");

        let mismatch_openai_err =
            commands::ai_generate_commit_message_production_with_keychain_and_window(
                AiGenerateCommitRequest {
                    repo_id: snap.repo_id.clone(),
                    request_id: "r2-p0-01-mismatch-openai".to_string(),
                    operation_id: "op-r2-p0-01-mismatch-openai".to_string(),
                    index_version: snap.index_version,
                    commit_mode: AiCommitMode::Normal,
                    base_oid: snap.head_oid.clone(),
                    draft_revision: 1,
                    config_version: Some(v3),
                    expected_base_url: Some("https://api.openai.com/v1".to_string()),
                    expected_model: Some("gpt-4o-mini".to_string()),
                },
                &restarted_keychain,
                Some("main".to_string()),
                |_| Ok(()),
            )
            .await
            .expect_err(
                "private key must NEVER be sent to https://api.openai.com/v1 without re-save",
            );
        assert_eq!(mismatch_openai_err.code, AppErrorCode::AuthFailed);
        assert_eq!(
            mismatch_openai_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("ai_endpoint_binding_mismatch")
        );
        assert_eq!(backend.get_calls(), 0);

        // 4. 恢复到与密钥绑定的私有端点后，首次实际生成按需读取系统钥匙串（恰好 1 次）并成功完成
        commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": v4,
                    "baseUrl": private_url,
                    "model": "corp-private-model"
                })
            ),
            None,
        )
        .await
        .expect("restore bound private endpoint v4");

        let private_res = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "r2-p0-01-private-ok".to_string(),
                operation_id: "op-r2-p0-01-private-ok".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(v4),
                expected_base_url: Some(private_url.clone()),
                expected_model: Some("corp-private-model".to_string()),
            },
            &restarted_keychain,
            Some("main".to_string()),
            |_| Ok(()),
        )
        .await
        .expect("generation to matching bound private endpoint must succeed");
        assert_eq!(
            private_res.parsed.subject,
            "feat(private): generated strictly on bound endpoint"
        );
        assert_eq!(
            backend.get_calls(),
            1,
            "first actual generation must lazily read OS keychain exactly once"
        );
        assert_eq!(private_server.recorded_requests().len(), 1);
        assert!(default_fallback_server.recorded_requests().is_empty());

        // 5. 用户显式重新保存密钥确认新端点后，新端点生成才放行
        commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": v5,
                    "baseUrl": fallback_url,
                    "model": "gpt-4o-mini"
                })
            ),
            None,
        )
        .await
        .expect("sync fallback endpoint v5");
        handle_ai_secret_set_with_keychain(
            &json!({
                "apiKey": "sk-new-explicit-fallback-key",
                "baseUrl": fallback_url
            })
            .to_string(),
            &restarted_keychain,
        )
        .expect("re-save key explicitly bound to new endpoint");

        let fallback_ok = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "r2-p0-01-fallback-after-resave".to_string(),
                operation_id: "op-r2-p0-01-fallback-after-resave".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 2,
                config_version: Some(v5),
                expected_base_url: Some(fallback_url.clone()),
                expected_model: Some("gpt-4o-mini".to_string()),
            },
            &restarted_keychain,
            Some("main".to_string()),
            |_| Ok(()),
        )
        .await
        .expect("generation to new endpoint must succeed after explicit key re-save");
        assert_eq!(
            fallback_ok.parsed.subject,
            "feat(default): allowed only after explicit re-save"
        );
        assert_eq!(default_fallback_server.recorded_requests().len(), 1);

        assert!(guard.close_async().await);
    });
}

#[test]
fn wave_10e_r2_p0_07_dual_window_config_binding_versioned_clear_and_malformed_sync() {
    let repo = FixtureRepo::normal_repo(2026_1023);
    repo.try_write_repo_file("src/dual_window.rs", b"pub const DUAL_WIN: u32 = 7;\n")
        .expect("write src/dual_window.rs");
    run_fixture_git_ok(&repo, &["add", "src/dual_window.rs"]);

    let tmp_meta = ExclusiveTempDir::new("turret-10e-r2-p0-07-meta").expect("create meta temp dir");
    let meta_dir = tmp_meta.path().join("app-data");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let _cfg_lock = ai_config_test_lock().lock().await;
        clear_ai_runtime_config();
        let _reset_guard = AiRuntimeConfigResetGuard;

        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for P0-07 dual-window test");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        let server_a = MockSseServer::start_sequence(vec![SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("feat(win-a): should never be called when stale\n"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO)])
        .expect("start mock HTTP endpoint A");

        let server_b = MockSseServer::start_sequence(vec![SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("feat(win-b): generated cleanly by window B\n"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO)])
        .expect("start mock HTTP endpoint B");

        let url_a = server_a.url("/v1");
        let url_b = server_b.url("/v1");

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            &meta_dir,
        );

        let base_ver = get_confirmed_ai_config_version();
        let ver_a = base_ver + 1;
        let ver_b = base_ver + 2;
        let ver_bad_sync = base_ver + 3;
        let ver_clear_b = base_ver + 4;

        // 1. 窗口 A 确认端点 A（ver_a），随后窗口 B 确认端点 B（ver_b）并绑定密钥到端点 B
        commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": ver_a,
                    "baseUrl": url_a,
                    "model": "model-win-a"
                })
            ),
            None,
        )
        .await
        .expect("window A syncs endpoint A");
        assert_eq!(get_confirmed_ai_config_version(), ver_a);
        assert_eq!(get_active_ai_config_version(), Some(ver_a));

        commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": ver_b,
                    "baseUrl": url_b,
                    "model": "model-win-b"
                })
            ),
            None,
        )
        .await
        .expect("window B syncs endpoint B");
        handle_ai_secret_set_with_keychain(
            &json!({ "apiKey": "sk-window-b-bound-secret", "baseUrl": url_b }).to_string(),
            &keychain,
        )
        .expect("window B binds key to endpoint B");
        assert_eq!(get_confirmed_ai_config_version(), ver_b);
        assert_eq!(get_active_ai_config_version(), Some(ver_b));

        // 2. 窗口 A 持旧 configVersion (ver_a) 发起生成 -> 必须被拒绝且端点 B 零收到请求
        let stale_win_a_err = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-07-win-a-stale-ver".to_string(),
                operation_id: "op-p0-07-win-a-stale-ver".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(ver_a),
                expected_base_url: Some(url_a.clone()),
                expected_model: Some("model-win-a".to_string()),
            },
            &keychain,
            Some("win-a".to_string()),
            |_| Ok(()),
        )
        .await
        .expect_err("window A with stale configVersion must be rejected instead of calling endpoint B");
        assert_eq!(stale_win_a_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_win_a_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("ai_config_version_mismatch")
        );
        assert!(server_a.recorded_requests().is_empty());
        assert!(server_b.recorded_requests().is_empty());

        // 缺失 configVersion 或端点/模型绑定不符的生成请求同样全部拒绝且零 HTTP 请求
        let missing_cfg_ver_err = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-07-missing-cfg-ver".to_string(),
                operation_id: "op-p0-07-missing-cfg-ver".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: None,
                expected_base_url: Some(url_b.clone()),
                expected_model: Some("model-win-b".to_string()),
            },
            &keychain,
            Some("win-a".to_string()),
            |_| Ok(()),
        )
        .await
        .expect_err("generation missing configVersion must be rejected");
        assert_eq!(missing_cfg_ver_err.code, AppErrorCode::InvalidInput);

        let mismatched_url_err = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-07-mismatch-url".to_string(),
                operation_id: "op-p0-07-mismatch-url".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(ver_b),
                expected_base_url: Some(url_a.clone()),
                expected_model: Some("model-win-b".to_string()),
            },
            &keychain,
            Some("win-a".to_string()),
            |_| Ok(()),
        )
        .await
        .expect_err("generation with mismatched expectedBaseUrl must be rejected");
        assert_eq!(mismatched_url_err.code, AppErrorCode::StaleState);

        let mismatched_model_err = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-07-mismatch-model".to_string(),
                operation_id: "op-p0-07-mismatch-model".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(ver_b),
                expected_base_url: Some(url_b.clone()),
                expected_model: Some("model-win-a".to_string()),
            },
            &keychain,
            Some("win-a".to_string()),
            |_| Ok(()),
        )
        .await
        .expect_err("generation with mismatched expectedModel must be rejected");
        assert_eq!(mismatched_model_err.code, AppErrorCode::StaleState);
        assert!(server_b.recorded_requests().is_empty());

        // 3. 窗口 A 迟到的旧版本 / 同版本 / 无版本 ai.config.clear 必须被拒绝且不清除端点 B
        for stale_clear in [
            "ai.config.clear".to_string(),
            format!("ai.config.clear:{}", json!({ "configVersion": ver_a })),
            format!("ai.config.clear:{}", json!({ "configVersion": ver_b })),
            r#"ai.config.clear:{"configVersion":null}"#.to_string(),
            r#"ai.config.clear:{"configVersion":0}"#.to_string(),
        ] {
            let clear_err = commands::action_dispatch(stale_clear, None)
                .await
                .expect_err("late/stale ai.config.clear must be rejected");
            assert_eq!(clear_err.code, AppErrorCode::StaleState);
            assert!(is_ai_runtime_configured());
            assert_eq!(get_confirmed_ai_config_version(), ver_b);
            assert_eq!(get_active_ai_config_version(), Some(ver_b));
            assert_eq!(
                get_configured_ai_runtime_config()
                    .expect("endpoint B must remain active")
                    .client_config
                    .base_url,
                url_b
            );
        }

        // 4. 畸形 ai.config.sync 载荷绝不得清空或篡改已有活跃配置 B
        for malformed_sync in [
            "ai.config.sync:".to_string(),
            "ai.config.sync:{not-json".to_string(),
            "ai.config.sync:[\"not-an-object\"]".to_string(),
            r#"ai.config.sync:{"configVersion":"invalid","baseUrl":"http://127.0.0.1:1/v1","model":"x"}"#.to_string(),
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": ver_bad_sync,
                    "baseUrl": "http://remote.insecure.example/v1",
                    "model": "bad-model"
                })
            ),
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": ver_bad_sync,
                    "baseUrl": "",
                    "model": "bad-model"
                })
            ),
        ] {
            let bad_err = commands::action_dispatch(malformed_sync, None)
                .await
                .expect_err("malformed ai.config.sync must return InvalidInput");
            assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
            assert!(is_ai_runtime_configured());
            assert_eq!(get_confirmed_ai_config_version(), ver_b);
            assert_eq!(get_active_ai_config_version(), Some(ver_b));
            let active = get_configured_ai_runtime_config().expect("active B preserved");
            assert_eq!(active.client_config.base_url, url_b);
            assert_eq!(active.client_config.model, "model-win-b");
        }

        // 5. 窗口 B 持匹配配置版本与端点发起生成 -> 精准路由至端点 B 并成功返回
        let win_b_res = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-07-win-b-ok".to_string(),
                operation_id: "op-p0-07-win-b-ok".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(ver_b),
                expected_base_url: Some(url_b.clone()),
                expected_model: Some("model-win-b".to_string()),
            },
            &keychain,
            Some("win-b".to_string()),
            |_| Ok(()),
        )
        .await
        .expect("window B generation with matching configVersion & endpoint must succeed");
        assert_eq!(
            win_b_res.parsed.subject,
            "feat(win-b): generated cleanly by window B"
        );
        assert_eq!(server_b.recorded_requests().len(), 1);
        assert!(server_a.recorded_requests().is_empty());

        // 6. 窗口 B 使用合法递增版本清除配置 -> 清除 active 并推进水位至 ver_clear_b
        commands::action_dispatch(
            format!("ai.config.clear:{}", json!({ "configVersion": ver_clear_b })),
            None,
        )
        .await
        .expect("versioned clear > watermark must succeed");
        assert!(!is_ai_runtime_configured());
        assert_eq!(get_active_ai_config_version(), None);
        assert_eq!(get_confirmed_ai_config_version(), ver_clear_b);

        assert!(guard.close_async().await);
    });
}

#[test]
fn wave_10e_r2_p0_01_unbound_credentials_and_metadata_write_failure_block_generation() {
    let repo = FixtureRepo::normal_repo(2026_1024);
    repo.try_write_repo_file(
        "src/unbound_guard.rs",
        b"pub const UNBOUND_GUARD: &str = \"must-require-endpoint-binding\";\n",
    )
    .expect("write src/unbound_guard.rs");
    run_fixture_git_ok(&repo, &["add", "src/unbound_guard.rs"]);

    let tmp_meta =
        ExclusiveTempDir::new("turret-10e-r2-p0-01-unbound").expect("create meta temp dir");
    let meta_dir = tmp_meta.path().join("app-data");
    let meta_file_path = meta_dir.join(KEYCHAIN_METADATA_FILE_NAME);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let _cfg_lock = ai_config_test_lock().lock().await;
        clear_ai_runtime_config();
        let _reset_guard = AiRuntimeConfigResetGuard;

        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for R2-NEW-P0-01 unbound/fail-closed test");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        let target_server = MockSseServer::start_sequence(vec![SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("feat(auth): allowed after explicit endpoint binding\n"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO)])
        .expect("start target mock SSE server");
        let target_url = target_server.url("/v1");

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            &meta_dir,
        );

        // 1. 无 active 且无 baseUrl 时保存旧式未绑定凭据：status 显式报告 endpointBindingRequired=true，严格 0 次 get_secret()
        handle_ai_secret_set_with_keychain(
            &json!({ "apiKey": "sk-legacy-unbound-cred-01" }).to_string(),
            &keychain,
        )
        .expect("save legacy unbound credential");
        let unbound_status = handle_ai_secret_status_with_keychain(&keychain)
            .expect("status for unbound credential");
        assert_eq!(unbound_status["configured"], json!(true));
        assert_eq!(unbound_status["hasBoundEndpoint"], json!(false));
        assert_eq!(unbound_status["endpointBindingRequired"], json!(true));
        assert_eq!(backend.get_calls(), 0);

        let base_ver = get_confirmed_ai_config_version();
        let v1 = base_ver + 1;
        commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": v1,
                    "baseUrl": target_url,
                    "model": "gpt-4o-mini"
                })
            ),
            None,
        )
        .await
        .expect("sync target endpoint v1");

        // 未绑定凭据发起生产生成必须被拒绝（AuthFailed + ai_endpoint_binding_missing），严格 0 次 get_secret() 且 0 HTTP 请求
        let unbound_gen_err =
            commands::ai_generate_commit_message_production_with_keychain_and_window(
                AiGenerateCommitRequest {
                    repo_id: snap.repo_id.clone(),
                    request_id: "r2-p0-01-unbound-reject".to_string(),
                    operation_id: "op-r2-p0-01-unbound-reject".to_string(),
                    index_version: snap.index_version,
                    commit_mode: AiCommitMode::Normal,
                    base_oid: snap.head_oid.clone(),
                    draft_revision: 1,
                    config_version: Some(v1),
                    expected_base_url: Some(target_url.clone()),
                    expected_model: Some("gpt-4o-mini".to_string()),
                },
                &keychain,
                Some("main".to_string()),
                |_| Ok(()),
            )
            .await
            .expect_err("configured but unbound credential must be rejected");
        assert_eq!(unbound_gen_err.code, AppErrorCode::AuthFailed);
        assert!(!unbound_gen_err.retryable);
        assert_eq!(
            unbound_gen_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("ai_endpoint_binding_missing")
        );
        assert_eq!(backend.get_calls(), 0);
        assert!(target_server.recorded_requests().is_empty());

        // 2. 元数据持久化写入失败时必须保持 fail-closed 不可生成态（用同名目录阻塞元数据路径模拟磁盘写失败）
        if meta_file_path.exists() {
            fs::remove_file(&meta_file_path).expect("remove existing metadata file");
        }
        fs::create_dir_all(&meta_file_path).expect("create blocking directory at metadata file");

        let meta_err = handle_ai_secret_set_with_keychain(
            &json!({
                "apiKey": "sk-meta-write-fail-02",
                "baseUrl": target_url
            })
            .to_string(),
            &keychain,
        )
        .expect_err("metadata write failure during ai.secret.set must return IoError");
        assert_eq!(meta_err.code, AppErrorCode::IoError);

        let failed_status = handle_ai_secret_status_with_keychain(&keychain)
            .expect("status after failed update remains fail-closed");
        assert_eq!(failed_status["configured"], json!(false));
        assert_eq!(failed_status["hasBoundEndpoint"], json!(false));
        assert_eq!(failed_status["endpointBindingRequired"], json!(false));
        assert_eq!(backend.get_calls(), 0);

        let after_meta_fail_err =
            commands::ai_generate_commit_message_production_with_keychain_and_window(
                AiGenerateCommitRequest {
                    repo_id: snap.repo_id.clone(),
                    request_id: "r2-p0-01-after-meta-fail".to_string(),
                    operation_id: "op-r2-p0-01-after-meta-fail".to_string(),
                    index_version: snap.index_version,
                    commit_mode: AiCommitMode::Normal,
                    base_oid: snap.head_oid.clone(),
                    draft_revision: 2,
                    config_version: Some(v1),
                    expected_base_url: Some(target_url.clone()),
                    expected_model: Some("gpt-4o-mini".to_string()),
                },
                &keychain,
                Some("main".to_string()),
                |_| Ok(()),
            )
            .await
            .expect_err("generation after metadata persistence failure must be blocked");
        assert_eq!(after_meta_fail_err.code, AppErrorCode::AuthFailed);
        assert_eq!(backend.get_calls(), 0);
        assert!(target_server.recorded_requests().is_empty());

        // 3. 恢复磁盘并重新保存密钥建立端点绑定后，状态恢复正常且匹配端点生成放行
        fs::remove_dir(&meta_file_path).expect("remove blocking directory");
        handle_ai_secret_set_with_keychain(
            &json!({
                "apiKey": "sk-bound-and-ready-03",
                "baseUrl": target_url
            })
            .to_string(),
            &keychain,
        )
        .expect("re-save credential with valid binding must succeed");

        let bound_status = handle_ai_secret_status_with_keychain(&keychain).expect("bound status");
        assert_eq!(bound_status["configured"], json!(true));
        assert_eq!(bound_status["hasBoundEndpoint"], json!(true));
        assert_eq!(bound_status["endpointBindingRequired"], json!(false));
        assert_eq!(backend.get_calls(), 0);

        let gen_ok = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "r2-p0-01-bound-ok".to_string(),
                operation_id: "op-r2-p0-01-bound-ok".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 3,
                config_version: Some(v1),
                expected_base_url: Some(target_url.clone()),
                expected_model: Some("gpt-4o-mini".to_string()),
            },
            &keychain,
            Some("main".to_string()),
            |_| Ok(()),
        )
        .await
        .expect("generation must succeed once valid endpoint binding is established");
        assert_eq!(
            gen_ok.parsed.subject,
            "feat(auth): allowed after explicit endpoint binding"
        );
        assert_eq!(backend.get_calls(), 1);
        assert_eq!(target_server.recorded_requests().len(), 1);

        assert!(guard.close_async().await);
    });
}

#[test]
fn wave_10e_r2_p0_07_same_version_cross_window_clear_race_and_cas_watermark() {
    let repo = FixtureRepo::normal_repo(2026_1025);
    repo.try_write_repo_file(
        "src/p0_07_cas_race.rs",
        b"pub const P0_07_CAS_RACE: u64 = 6;\n",
    )
    .expect("write src/p0_07_cas_race.rs");
    run_fixture_git_ok(&repo, &["add", "src/p0_07_cas_race.rs"]);

    let tmp_meta =
        ExclusiveTempDir::new("turret-10e-r2-p0-07-cas-meta").expect("create meta temp dir");
    let meta_dir = tmp_meta.path().join("app-data");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let _cfg_lock = ai_config_test_lock().lock().await;
        clear_ai_runtime_config();
        let _reset_guard = AiRuntimeConfigResetGuard;

        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for P0-07 same-version clear race test");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        let server_b = MockSseServer::start_sequence(vec![SseScript::new()
            .push_chunk_str(
                &make_openai_sse_chunk("feat(p0-07): window B v6 preserved against late clear\n"),
                Duration::ZERO,
            )
            .push_chunk_str("data: [DONE]\n\n", Duration::ZERO)])
        .expect("start window B mock SSE server");
        let url_a = "https://window-a-baseline.example.test/v1".to_string();
        let url_b = server_b.url("/v1");

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            &meta_dir,
        );

        // 1. 建立双窗口共同观测到的基线水位 v5（基于当前进程单调水位偏移确保无跨测试冲突）
        let v5 = get_confirmed_ai_config_version() + 5;
        let v6 = v5 + 1;
        let v7 = v5 + 2;

        let sync_v5_res = commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": v5,
                    "baseUrl": url_a,
                    "model": "model-shared-v5"
                })
            ),
            None,
        )
        .await
        .expect("establish shared baseline v5");
        assert_eq!(
            sync_v5_res,
            Some(json!({
                "confirmedConfigVersion": v5,
                "activeConfigVersion": v5
            }))
        );
        let status_v5 =
            handle_ai_secret_status_with_keychain(&keychain).expect("status at baseline v5");
        assert_eq!(status_v5["confirmedConfigVersion"], json!(v5));
        assert_eq!(status_v5["activeConfigVersion"], json!(v5));

        // 2. 窗口 B 从共享基线 v5 抢先同步成为 v6，并绑定凭据至端点 B
        let sync_v6_res = commands::action_dispatch(
            format!(
                "ai.config.sync:{}",
                json!({
                    "configVersion": v6,
                    "expectedBaseConfigVersion": v5,
                    "baseUrl": url_b,
                    "model": "model-win-b-v6"
                })
            ),
            None,
        )
        .await
        .expect("window B sync v6 with matching baseline v5 must succeed");
        assert_eq!(
            sync_v6_res,
            Some(json!({
                "confirmedConfigVersion": v6,
                "activeConfigVersion": v6
            }))
        );
        handle_ai_secret_set_with_keychain(
            &json!({ "apiKey": "sk-win-b-v6-secret", "baseUrl": url_b }).to_string(),
            &keychain,
        )
        .expect("window B binds secret to endpoint B");

        // 3. 窗口 A 从同水位 v5 出发，迟到发出同版本 clear(v6) / 同版本+旧基线 clear(v6, base=v5) / 高版本+旧基线 clear(v7, base=v5)：
        // 全部必须被拒绝返回 StaleState 且暴露权威水位 v6，绝不可清除窗口 B 的 active v6！
        let same_ver_no_base_err = commands::action_dispatch(
            format!("ai.config.clear:{}", json!({ "configVersion": v6 })),
            None,
        )
        .await
        .expect_err("window A same-version clear(v6) without baseline must be rejected");
        assert_eq!(same_ver_no_base_err.code, AppErrorCode::StaleState);
        let d1 = same_ver_no_base_err
            .details
            .as_ref()
            .expect("stale details");
        assert_eq!(d1["reason"], json!("stale_config_version"));
        assert_eq!(
            d1["conflictKind"],
            json!("version_not_greater_than_watermark")
        );
        assert_eq!(d1["confirmedConfigVersion"], json!(v6));
        assert_eq!(d1["latestConfigVersion"], json!(v6));
        assert_eq!(d1["activeConfigVersion"], json!(v6));
        assert_eq!(d1["incomingConfigVersion"], json!(v6));

        let same_ver_old_base_err = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                json!({
                    "configVersion": v6,
                    "expectedBaseConfigVersion": v5
                })
            ),
            None,
        )
        .await
        .expect_err("window A same-version clear(v6, base=v5) must be rejected");
        assert_eq!(same_ver_old_base_err.code, AppErrorCode::StaleState);
        let d2 = same_ver_old_base_err
            .details
            .as_ref()
            .expect("stale details");
        assert_eq!(d2["reason"], json!("stale_config_version"));
        assert_eq!(d2["conflictKind"], json!("base_version_mismatch"));
        assert_eq!(d2["confirmedConfigVersion"], json!(v6));
        assert_eq!(d2["activeConfigVersion"], json!(v6));
        assert_eq!(d2["expectedBaseConfigVersion"], json!(v5));

        let higher_ver_old_base_err = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                json!({
                    "configVersion": v7,
                    "expectedBaseConfigVersion": v5
                })
            ),
            None,
        )
        .await
        .expect_err("window A higher-version clear(v7) with stale baseline v5 must be rejected");
        assert_eq!(higher_ver_old_base_err.code, AppErrorCode::StaleState);
        let d3 = higher_ver_old_base_err
            .details
            .as_ref()
            .expect("stale details");
        assert_eq!(d3["conflictKind"], json!("base_version_mismatch"));
        assert_eq!(d3["confirmedConfigVersion"], json!(v6));
        assert_eq!(d3["activeConfigVersion"], json!(v6));

        let invalid_base_err = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                json!({
                    "configVersion": v7,
                    "expectedBaseConfigVersion": -1
                })
            ),
            None,
        )
        .await
        .expect_err("negative expectedBaseConfigVersion must fail with InvalidInput");
        assert_eq!(invalid_base_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            invalid_base_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("invalid_expected_base_config_version")
        );

        // 4. 校验窗口 B 的 active v6 保持原封不动且可正常完成生成
        assert!(is_ai_runtime_configured());
        assert_eq!(get_active_ai_config_version(), Some(v6));
        assert_eq!(get_confirmed_ai_config_version(), v6);
        let intact_b = get_configured_ai_runtime_config().expect("window B v6 must remain active");
        assert_eq!(intact_b.client_config.base_url, url_b);
        assert_eq!(intact_b.client_config.model, "model-win-b-v6");

        let win_b_gen = commands::ai_generate_commit_message_production_with_keychain_and_window(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "p0-07-cas-win-b-v6-ok".to_string(),
                operation_id: "op-p0-07-cas-win-b-v6-ok".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(v6),
                expected_base_url: Some(url_b.clone()),
                expected_model: Some("model-win-b-v6".to_string()),
            },
            &keychain,
            Some("win-b".to_string()),
            |_| Ok(()),
        )
        .await
        .expect("window B generation on preserved v6 must succeed");
        assert_eq!(
            win_b_gen.parsed.subject,
            "feat(p0-07): window B v6 preserved against late clear"
        );
        assert_eq!(server_b.recorded_requests().len(), 1);

        // 5. 窗口 B 使用合法递增版本 v7 + 匹配基线 v6 清除 -> 正常生效并返回最新权威水位
        let valid_clear_res = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                json!({
                    "configVersion": v7,
                    "expectedBaseConfigVersion": v6
                })
            ),
            None,
        )
        .await
        .expect("strictly newer clear(v7) with matching baseline v6 must succeed");
        assert_eq!(
            valid_clear_res,
            Some(json!({
                "confirmedConfigVersion": v7,
                "activeConfigVersion": serde_json::Value::Null
            }))
        );
        assert!(!is_ai_runtime_configured());
        assert_eq!(get_active_ai_config_version(), None);
        assert_eq!(get_confirmed_ai_config_version(), v7);

        let status_after_v7_clear =
            handle_ai_secret_status_with_keychain(&keychain).expect("status after v7 clear");
        assert_eq!(status_after_v7_clear["confirmedConfigVersion"], json!(v7));
        assert_eq!(
            status_after_v7_clear["activeConfigVersion"],
            serde_json::Value::Null
        );

        assert!(guard.close_async().await);
    });
}
