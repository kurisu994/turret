//! M1.0（a01–a16）、故障注入反向证明与 Q0/Q10 纯粹工具审计后端验收套件
//!
//! 约束说明：
//! - 全部基于真实临时目录、真实 Git 命令与离线本地 MockSseServer，零外网依赖；
//! - 不使用 Tokio 宏（手动构造单/多线程运行时）；
//! - 零平台条件编译属性（统一通过 `turret_lib::platform::current_platform()` 等运行时 API）。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::support::fixtures::{make_minimal_png, make_valid_ico, FixtureHookKind, FixtureRepo};
use crate::support::sse::{DisconnectReason, MockSseServer, SseScript};

use turret_lib::ai::client::{
    normalize_chat_completions_url, parse_commit_message, stream_commit_message,
    strip_outer_commit_fence, AiCancelHandle, AiClientConfig, AiStreamIdentity,
};
use turret_lib::ai::context::{build_ai_commit_context, AiContextOptions};
use turret_lib::ai::keychain::{
    sanitize_keychain_diagnostic, KeychainBackend, KeychainBackendError, KeychainManager,
    SecretAccountMetadata, SecretString, DEFAULT_SECRET_CACHE_TTL, KEYCHAIN_METADATA_FILE_NAME,
    KEYCHAIN_SERVICE,
};
use turret_lib::env_fix::{CancellationToken, EnvFixState, EnvPathStatus, ProcessRunner};
use turret_lib::git::cli_writer::{
    commit, create_branch_at_head, execute_operation_exit, stage_paths, unstage_paths,
    CreateBranchAtHeadRequest, HookOutputSink, OperationExitRequest,
};
use turret_lib::git::reader::{
    compute_index_fingerprint, invalidate_image_previews_for_version, is_partially_staged,
    read_file_diff, read_raw_diff_for_fixed_snapshot, release_image_preview_handle,
    release_image_previews_for_repo, resolve_image_preview_handle,
    resolve_image_preview_handle_strict, RawDiffBasis,
};
use turret_lib::git::state::{
    probe_repo_state, resolve_git_paths, validate_state_action, OperationExitAction, StateAction,
};
use turret_lib::ipc::{
    sanitize_diagnostic, AiCommitMode, AiGenerateCommitRequest, AppErrorCode, CommitRequest,
    DiffBasis, DiffKind, DiffRequest, DiffResponse, DiffTruncatedReason, FileChangeStatus,
    HeadKind, IpcEventEnvelope, IpcStreamFrame, LayoutSnapshot, RepoOperationKind,
    StagePathsRequest, UnstagePathsRequest, WindowKind, MIN_RIGHT_PANEL_WIDTH, MIN_SIDEBAR_WIDTH,
    MIN_WINDOW_WIDTH,
};
use turret_lib::platform::{
    atomic_replace_file, build_git_command_spec, current_platform, set_executable_permissions,
    AuthMode, CancellationPolicy, ExclusiveTempDir, PathResolutionMode, PlatformTarget,
    CREATE_NO_WINDOW,
};
use turret_lib::repo_manager::{RepoManager, WriteOpRequest};
use turret_lib::thresholds::{
    DIFF_CHUNK_MAX_BYTES, DIFF_CHUNK_MAX_LINES, MAX_DIFF_BYTES, MAX_DIFF_LINES, MAX_DIFF_LINE_CHARS,
};
use turret_lib::watcher::{classify_watched_path, RepoWatcher, WatchConfig, WatchedPathClass};
use turret_lib::{
    active_ai_generation_count, build_action_dispatch_envelope, build_native_menu_spec,
    cancel_ai_generation_with_status, commands, dispatch_action_envelope_to_targets,
    dispatch_ipc_smoke, layout_load_in_dir, layout_save_in_dir, register_action_dispatch_listener,
    resolve_turret_preview_uri, sanitize_loaded_layout, shared_ai_session_registry,
    unregister_action_dispatch_listener, validate_layout_app_data_dir, validate_layout_ownership,
    validate_layout_snapshot_for_save, ActionDispatchEventPayload, ActionTargetWindow,
    AiCancelStatus, ACTION_DISPATCH_EVENT, REGISTERED_IPC_COMMANDS,
};

const IPC_COMMANDS_CONTRACT_JSON: &str =
    include_str!("../../../tests/fixtures/contracts/ipc-commands.json");
const ACTIONS_EXPECTED_CONTRACT_JSON: &str =
    include_str!("../../../tests/fixtures/contracts/actions-expected.json");

/// 构造单线程 Tokio 运行时（不依赖 tokio macros 特性）
fn build_current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

/// 构造多线程 Tokio 运行时（供并发队列、监听与流式取消测试使用）
fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

/// 在夹具仓库中执行 Git 命令并断言成功
fn run_git_ok(repo: &FixtureRepo, args: &[&str]) -> Output {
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

/// 读取 `<repo>/.git/index` 原始字节快照（验证纯只读操作绝不改写 Index）
fn read_git_index_bytes(repo: &FixtureRepo) -> Vec<u8> {
    fs::read(repo.path().join(".git").join("index")).expect("read .git/index bytes")
}

/// 通过 `git cat-file blob` 读取 HEAD 或 Index 指定路径的原始字节
fn read_git_blob(repo: &FixtureRepo, spec: &str) -> Vec<u8> {
    run_git_ok(repo, &["cat-file", "blob", spec]).stdout
}

/// 构造常规 `DiffRequest`
fn make_diff_req(
    repo_id: &str,
    repo_path: &str,
    basis: DiffBasis,
    ignore_whitespace: bool,
    state_version: u64,
    index_version: u64,
    request_id: &str,
) -> DiffRequest {
    DiffRequest {
        repo_id: repo_id.to_string(),
        repo_path: repo_path.to_string(),
        basis,
        ignore_whitespace,
        state_version,
        index_version,
        request_id: Some(request_id.to_string()),
        hunk_index: None,
        chunk_index: None,
        commit_oid: None,
        parent_oid: None,
    }
}

/// 构造 OpenAI 兼容 SSE 帧文本
fn make_sse_chunk(content: &str) -> String {
    let payload = json!({
        "id": "chatcmpl-acceptance-a",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "content": content },
            "finish_reason": Value::Null
        }]
    });
    format!("data: {payload}\n\n")
}

/// 进程级共享 `RepoManager` 自动清理守卫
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

/// 离线内存密钥后端，带读取次数计数以验证启动与 `is_configured` 零钥匙串回读
struct CountingMemoryKeychain {
    entries: Mutex<HashMap<(String, String), SecretString>>,
    get_count: AtomicUsize,
}

impl CountingMemoryKeychain {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            get_count: AtomicUsize::new(0),
        }
    }

    fn get_calls(&self) -> usize {
        self.get_count.load(Ordering::SeqCst)
    }
}

impl KeychainBackend for CountingMemoryKeychain {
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
        self.get_count.fetch_add(1, Ordering::SeqCst);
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

/// RAII 动作事件监听器清理守卫，防止测试 panic 时遗留全局监听器
struct ActionListenerGuard {
    id: u64,
}

impl Drop for ActionListenerGuard {
    fn drop(&mut self) {
        let _ = unregister_action_dispatch_listener(self.id);
    }
}

/// 按 RFC 3986 对 `turret-preview` 查询参数值进行百分号编码
fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 构造 `turret-preview://localhost/image?...` 协议测试 URI
fn build_turret_preview_test_uri(
    handle: &str,
    repo_id: &str,
    basis: DiffBasis,
    state_version: u64,
    index_version: u64,
    side: &str,
    fingerprint: &str,
) -> String {
    let basis_str = match basis {
        DiffBasis::Staged => "Staged",
        DiffBasis::Unstaged => "Unstaged",
        DiffBasis::Commit => "Commit",
    };
    format!(
        "turret-preview://localhost/image?handle={}&repoId={}&basis={}&stateVersion={}&indexVersion={}&side={}&fingerprint={}",
        percent_encode_query_value(handle),
        percent_encode_query_value(repo_id),
        basis_str,
        state_version,
        index_version,
        percent_encode_query_value(side),
        percent_encode_query_value(fingerprint),
    )
}

/// 独立严格校验函数（支持 Staged 与 Unstaged 双基准四侧）：
/// 校验 DTO 维度、体积与指纹，同时经 `resolve_image_preview_handle_strict`、`resolve_image_preview_handle`
/// 与 `resolve_turret_preview_uri` 三路验证实际预览字节严格等于预期版本字节（即便 DTO 元数据一致也能抓出换句柄/错图）
#[allow(clippy::too_many_arguments)]
fn verify_image_diff_matches_expected_sides(
    diff: &DiffResponse,
    expected_basis: DiffBasis,
    expected_mime: &str,
    repo_id: &str,
    state_version: u64,
    index_version: u64,
    expected_old_bytes: &[u8],
    expected_new_bytes: &[u8],
    expected_old_dims: (u32, u32),
    expected_new_dims: (u32, u32),
) -> Result<(), String> {
    if diff.basis != expected_basis {
        return Err(format!(
            "expected {:?} basis, got {:?}",
            expected_basis, diff.basis
        ));
    }
    if diff.kind != DiffKind::Image {
        return Err(format!("expected DiffKind::Image, got {:?}", diff.kind));
    }
    let meta = diff
        .image_diff
        .as_ref()
        .ok_or_else(|| "missing image_diff metadata".to_string())?;
    let old_side = meta
        .old_side
        .as_ref()
        .ok_or_else(|| "missing old_side metadata".to_string())?;
    let new_side = meta
        .new_side
        .as_ref()
        .ok_or_else(|| "missing new_side metadata".to_string())?;

    if (old_side.width, old_side.height) != expected_old_dims {
        return Err(format!(
            "old_side dims mismatch: expected {:?}, got {:?}",
            expected_old_dims,
            (old_side.width, old_side.height)
        ));
    }
    if (new_side.width, new_side.height) != expected_new_dims {
        return Err(format!(
            "new_side dims mismatch: expected {:?}, got {:?}",
            expected_new_dims,
            (new_side.width, new_side.height)
        ));
    }
    if old_side.byte_size != expected_old_bytes.len() as u64 {
        return Err(format!(
            "old_side byte_size mismatch: expected {}, got {}",
            expected_old_bytes.len(),
            old_side.byte_size
        ));
    }
    if new_side.byte_size != expected_new_bytes.len() as u64 {
        return Err(format!(
            "new_side byte_size mismatch: expected {}, got {}",
            expected_new_bytes.len(),
            new_side.byte_size
        ));
    }
    if old_side.fingerprint == new_side.fingerprint {
        return Err("old_side and new_side fingerprints unexpectedly equal".to_string());
    }

    let old_handle = old_side
        .preview_handle
        .as_deref()
        .ok_or_else(|| "missing old_side preview_handle".to_string())?;
    let new_handle = new_side
        .preview_handle
        .as_deref()
        .ok_or_else(|| "missing new_side preview_handle".to_string())?;
    if old_handle == new_handle {
        return Err("old_side and new_side preview handles unexpectedly identical".to_string());
    }

    // 1. 严格句柄身份解析（校验 repoId / basis / stateVersion / indexVersion / side / fingerprint）
    let resolved_old = resolve_image_preview_handle_strict(
        old_handle,
        repo_id,
        expected_basis,
        state_version,
        index_version,
        "old",
        &old_side.fingerprint,
    )
    .map_err(|err| format!("failed strict resolving old preview handle: {err}"))?;
    let resolved_new = resolve_image_preview_handle_strict(
        new_handle,
        repo_id,
        expected_basis,
        state_version,
        index_version,
        "new",
        &new_side.fingerprint,
    )
    .map_err(|err| format!("failed strict resolving new preview handle: {err}"))?;

    if resolved_old.bytes != expected_old_bytes {
        return Err("old_side preview bytes do not match expected source bytes".to_string());
    }
    if resolved_new.bytes != expected_new_bytes {
        return Err("new_side preview bytes do not match expected source bytes".to_string());
    }

    // 2. 经 turret-preview 协议路径验证响应状态码、安全头、MIME 与原始字节
    for (side_name, handle_str, fp, expected_bytes) in [
        (
            "old",
            old_handle,
            old_side.fingerprint.as_str(),
            expected_old_bytes,
        ),
        (
            "new",
            new_handle,
            new_side.fingerprint.as_str(),
            expected_new_bytes,
        ),
    ] {
        let uri = build_turret_preview_test_uri(
            handle_str,
            repo_id,
            expected_basis,
            state_version,
            index_version,
            side_name,
            fp,
        );
        let resp = resolve_turret_preview_uri("GET", &uri, Some("tauri://localhost"));
        if resp.status != 200 {
            return Err(format!(
                "turret-preview {side_name} returned non-200 status {}",
                resp.status
            ));
        }
        if resp.content_type != expected_mime {
            return Err(format!(
                "turret-preview {side_name} Content-Type mismatch: expected {expected_mime}, got {}",
                resp.content_type
            ));
        }
        let has_header = |k: &str, v: &str| {
            resp.headers
                .iter()
                .any(|(hk, hv)| hk.eq_ignore_ascii_case(k) && hv == v)
        };
        if !has_header("X-Content-Type-Options", "nosniff")
            || !has_header("Cache-Control", "no-store")
            || !has_header("Content-Security-Policy", "default-src 'none'; sandbox")
        {
            return Err(format!(
                "turret-preview {side_name} missing required security headers: {:?}",
                resp.headers
            ));
        }
        if resp.body != expected_bytes {
            return Err(format!(
                "turret-preview {side_name} body bytes do not match expected source bytes"
            ));
        }
    }

    Ok(())
}

/// 独立严格校验函数：校验布局隔离归属与合法边界（供正常测试与故障注入共用）
fn verify_layout_isolation_and_bounds(
    expected_repo_id: &str,
    expected_sidebar_ratio: f64,
    loaded: &LayoutSnapshot,
) -> Result<(), String> {
    if loaded.repo_id.as_deref() != Some(expected_repo_id) {
        return Err(format!(
            "layout repo_id cross-repo leak: expected {:?}, got {:?}",
            Some(expected_repo_id),
            loaded.repo_id
        ));
    }
    validate_layout_snapshot_for_save(loaded)
        .map_err(|err| format!("invalid layout snapshot escaped bounds: {}", err.message))?;
    if (loaded.sidebar_ratio - expected_sidebar_ratio).abs() > 1e-4 {
        return Err(format!(
            "layout sidebar_ratio mismatch (possible cross-repo contamination): expected {expected_sidebar_ratio}, got {}",
            loaded.sidebar_ratio
        ));
    }
    Ok(())
}

/// 递归采集整个仓库（包含全部工作区文件与 `.git/**` 下的 `config`/`HEAD`/`refs`/`index` 等）的完整字节级快照（P1-09）
fn capture_repo_tree_and_git_snapshot(repo_root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, current: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let entries = fs::read_dir(current).expect("read directory for full byte snapshot");
        for entry_res in entries {
            let entry = entry_res.expect("read dir entry");
            let full_path = entry.path();
            let rel_path = full_path
                .strip_prefix(root)
                .expect("strip repo root prefix")
                .to_string_lossy()
                .replace('\\', "/");
            let meta = fs::symlink_metadata(&full_path).expect("read symlink_metadata");
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&full_path).expect("read symlink target");
                out.insert(rel_path, target.to_string_lossy().as_bytes().to_vec());
            } else if meta.is_dir() {
                walk(root, &full_path, out);
            } else if meta.is_file() {
                let bytes = fs::read(&full_path).expect("read file bytes for snapshot");
                out.insert(rel_path, bytes);
            }
        }
    }

    let mut map = BTreeMap::new();
    walk(repo_root, repo_root, &mut map);
    map
}

/// 校验参与操作的真实 Git 仓库操作前后文件清单与 `.git`（config/HEAD/refs/index）全部字节 100% 未变化（P1-09）
fn assert_repo_snapshot_unchanged(
    repo_root: &Path,
    before: &BTreeMap<String, Vec<u8>>,
    context: &str,
) {
    assert!(
        before.contains_key(".git/config")
            && before.contains_key(".git/HEAD")
            && before.contains_key(".git/index")
            && before.keys().any(|k| k.starts_with(".git/refs/")),
        "P1-09 snapshot precondition failed ({context}): expected real non-empty Git repo with .git/config, .git/HEAD, .git/refs, .git/index"
    );
    let after = capture_repo_tree_and_git_snapshot(repo_root);
    let before_keys: BTreeSet<&String> = before.keys().collect();
    let after_keys: BTreeSet<&String> = after.keys().collect();
    assert_eq!(
        after_keys,
        before_keys,
        "Q0/Q10 violation ({context}): repository file manifest changed (added={:?}, removed={:?})",
        after_keys.difference(&before_keys).collect::<Vec<_>>(),
        before_keys.difference(&after_keys).collect::<Vec<_>>()
    );
    for (rel_path, expected_bytes) in before {
        let actual_bytes = after.get(rel_path).expect("path exists in after snapshot");
        assert_eq!(
            actual_bytes, expected_bytes,
            "Q0/Q10 violation ({context}): bytes mutated in '{rel_path}'"
        );
    }
}

// ============================================================================
// a01: 环境修复、跨端命令构造与进程树级取消
// ============================================================================
#[test]
fn a01_env_fix_cross_platform_command_spec_and_process_tree_cancellation() {
    // 1. 跨端 Git 命令规格构造与策略验证（覆盖 Windows 与 macOS/Linux）
    let win_spec = build_git_command_spec(
        PlatformTarget::Windows,
        None,
        &["status", "--porcelain=v1", "-z"],
        Some("C:\\workspace\\repo"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    assert_eq!(win_spec.program, "git.exe");
    assert_eq!(win_spec.policy.creation_flags, Some(CREATE_NO_WINDOW));
    assert_eq!(
        win_spec.policy.cancellation,
        CancellationPolicy::ProcessTree
    );
    assert!(win_spec.policy.suppress_terminal_prompt);
    assert!(win_spec
        .policy
        .env_overrides
        .iter()
        .any(|(k, v)| k == "GIT_TERMINAL_PROMPT" && v == "0"));

    let mac_spec = build_git_command_spec(
        PlatformTarget::MacOs,
        Some("/opt/homebrew/bin/git"),
        &["status"],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    assert_eq!(mac_spec.program, "/opt/homebrew/bin/git");
    assert_eq!(mac_spec.policy.creation_flags, None);
    assert_eq!(
        mac_spec.policy.cancellation,
        CancellationPolicy::ProcessTree
    );
    assert!(!mac_spec.policy.suppress_terminal_prompt);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        // 2. EnvFixState 非阻塞初始回退、后台异步补全与超时回退
        let env_ok = EnvFixState::new();
        assert_eq!(env_ok.snapshot().status, EnvPathStatus::Fallback);
        let injected_dir = PathBuf::from("/turret/custom/bin");
        let injected_clone = injected_dir.clone();
        let status_ready = env_ok
            .spawn_background_refresh_with(Duration::from_secs(2), move || async move {
                Ok(vec![injected_clone])
            })
            .await
            .expect("join background refresh");
        assert_eq!(status_ready, EnvPathStatus::Ready);
        assert!(env_ok.snapshot().paths.contains(&injected_dir));

        let env_timeout = EnvFixState::new();
        let status_timeout = env_timeout
            .spawn_background_refresh_with(Duration::from_millis(30), || async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Ok(vec![PathBuf::from("/never/applied")])
            })
            .await
            .expect("join timed out refresh");
        assert_eq!(status_timeout, EnvPathStatus::Fallback);
        assert!(env_timeout.snapshot().diagnostic.is_some());

        // 3. ProcessRunner 真实子进程整树取消
        let runner = ProcessRunner::new(env_ok);
        let cancel_token = CancellationToken::new();
        let trigger_token = cancel_token.clone();

        let sleep_cmd = match current_platform() {
            PlatformTarget::Windows => {
                let mut cmd = Command::new("cmd");
                cmd.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
                cmd
            }
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let mut cmd = Command::new("sh");
                cmd.args(["-c", "sleep 30"]);
                cmd
            }
        };

        let cancel_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            trigger_token.cancel();
        });

        let started = Instant::now();
        let output = runner
            .run_command(
                sleep_cmd,
                Some(&cancel_token),
                Some(Duration::from_secs(10)),
            )
            .await
            .expect("ProcessRunner should return cancelled CommandOutput");
        cancel_task.await.expect("join cancel trigger task");

        assert!(output.cancelled, "long-running child must be cancelled");
        assert!(!output.success);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "process tree cancellation took too long: {:?}",
            started.elapsed()
        );
    });
}

// ============================================================================
// a02: Normal / Unborn / Detached 状态机识别、Unborn 根提交与 Detached 原地建分支
// ============================================================================
#[test]
fn a02_normal_unborn_detached_state_machine_and_actions() {
    let normal_repo = FixtureRepo::normal_repo(2026_2001);
    let unborn_repo = FixtureRepo::empty_unborn(2026_2002);
    let detached_repo = FixtureRepo::detached_head(2026_2003);

    // P2-03：确保根提交与状态机夹具已显式隔离本地签名与 Hooks 配置
    normal_repo
        .verify_isolated_local_config()
        .expect("normal_repo isolated config");
    unborn_repo
        .verify_isolated_local_config()
        .expect("unborn_repo isolated config");
    detached_repo
        .verify_isolated_local_config()
        .expect("detached_repo isolated config");

    // 1. Normal 状态机探测
    let normal_probe = probe_repo_state(normal_repo.path()).expect("probe normal repo");
    assert_eq!(normal_probe.head_kind, HeadKind::Normal);
    assert_eq!(normal_probe.head_branch.as_deref(), Some("main"));
    assert!(normal_probe.head_oid.is_some());
    assert_eq!(normal_probe.operation_kind, RepoOperationKind::None);
    assert!(normal_probe.allowed_actions.can_create_branch_at_head);

    // 2. Unborn 状态机探测与禁止原地建分支
    let unborn_probe = probe_repo_state(unborn_repo.path()).expect("probe unborn repo");
    assert_eq!(unborn_probe.head_kind, HeadKind::Unborn);
    assert!(unborn_probe.head_oid.is_none());
    assert!(!unborn_probe.allowed_actions.can_create_branch_at_head);
    let unborn_branch_err = validate_state_action(&unborn_probe, StateAction::CreateBranchAtHead)
        .expect_err("cannot create branch at unborn HEAD");
    assert_eq!(unborn_branch_err.code, AppErrorCode::InvalidInput);

    // 3. Detached 状态机探测
    let detached_probe = probe_repo_state(detached_repo.path()).expect("probe detached repo");
    assert_eq!(detached_probe.head_kind, HeadKind::Detached);
    assert!(detached_probe.head_branch.is_none());
    assert!(detached_probe.head_oid.is_some());
    assert!(detached_probe.allowed_actions.can_create_branch_at_head);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        // 4. Unborn 根提交全链路
        unborn_repo
            .try_write_repo_file("init.txt", b"first root commit\n")
            .expect("write init.txt");
        let (unborn_handle, unborn_snap) = manager
            .open_repo_handle(unborn_repo.path(), None)
            .await
            .expect("open unborn repo");
        assert_eq!(unborn_snap.head_kind, HeadKind::Unborn);

        let staged_snap = stage_paths(
            &unborn_handle,
            StagePathsRequest {
                repo_id: unborn_snap.repo_id.clone(),
                paths: vec!["init.txt".to_string()],
                operation_id: "op-a02-stage-root".to_string(),
                expected_state_version: unborn_snap.state_version,
                expected_index_version: unborn_snap.index_version,
            },
            None,
        )
        .await
        .expect("stage init.txt in unborn repo");
        assert!(staged_snap.allowed_actions.can_commit);

        let root_outcome = commit(
            &unborn_handle,
            CommitRequest {
                repo_id: staged_snap.repo_id.clone(),
                subject: "feat: initial root commit".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-a02-root-commit".to_string(),
                expected_state_version: staged_snap.state_version,
                expected_index_version: staged_snap.index_version,
            },
            None,
            None,
        )
        .await
        .expect("root commit on unborn repo should succeed");
        assert_eq!(root_outcome.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(
            root_outcome.snapshot.head_oid.as_deref(),
            Some(root_outcome.commit_oid.as_str())
        );
        assert!(
            root_outcome
                .snapshot
                .allowed_actions
                .can_create_branch_at_head
        );

        // 5. Detached HEAD 原地建分支（保持 Detached 不切走 HEAD）
        let (detached_handle, detached_snap) = manager
            .open_repo_handle(detached_repo.path(), None)
            .await
            .expect("open detached repo");
        let original_oid = detached_snap
            .head_oid
            .clone()
            .expect("detached HEAD has oid");
        let branch_outcome = create_branch_at_head(
            &detached_handle,
            CreateBranchAtHeadRequest::new("rescue-branch", "op-a02-branch")
                .with_expected_versions(
                    Some(detached_snap.state_version),
                    Some(detached_snap.index_version),
                ),
            None,
        )
        .await
        .expect("create branch at detached HEAD");
        assert_eq!(branch_outcome.branch_name, "rescue-branch");
        assert_eq!(branch_outcome.target_oid, original_oid);
        assert_eq!(branch_outcome.snapshot.head_kind, HeadKind::Detached);

        let resolved_ref = run_git_ok(&detached_repo, &["rev-parse", "refs/heads/rescue-branch"]);
        assert_eq!(
            String::from_utf8_lossy(&resolved_ref.stdout).trim(),
            original_oid
        );
    });
}

// ============================================================================
// a03: Merge / Rebase / Cherry-pick / Revert 冲突态探测与合法出口动作能力
// ============================================================================
#[test]
fn a03_merge_rebase_cherry_pick_revert_conflict_states_and_exits() {
    let cases = [
        (
            FixtureRepo::merge_conflict(2026_3001),
            RepoOperationKind::Merging,
            false,
        ),
        (
            FixtureRepo::rebase_conflict(2026_3002),
            RepoOperationKind::Rebasing,
            true,
        ),
        (
            FixtureRepo::cherry_pick_conflict(2026_3003),
            RepoOperationKind::CherryPicking,
            true,
        ),
        (
            FixtureRepo::revert_conflict(2026_3004),
            RepoOperationKind::Reverting,
            true,
        ),
    ];

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        for (idx, (repo, expected_op, expected_can_skip)) in cases.iter().enumerate() {
            let probe = probe_repo_state(repo.path()).expect("probe conflict repo");
            assert_eq!(probe.operation_kind, *expected_op);
            assert!(probe.conflict_count > 0);
            assert!(!probe.conflicted_paths.is_empty());

            // 存在未解决冲突时：严禁提交与继续，允许中止；仅 Rebase/CherryPick/Revert 允许 Skip
            assert!(!probe.allowed_actions.can_commit);
            assert!(!probe.allowed_actions.can_continue_operation);
            assert_eq!(probe.allowed_actions.can_skip_operation, *expected_can_skip);
            assert!(probe.allowed_actions.can_abort_operation);

            let commit_err = validate_state_action(&probe, StateAction::Commit)
                .expect_err("commit must be blocked under conflict");
            assert_eq!(commit_err.code, AppErrorCode::RepoConflict);

            let continue_err = validate_state_action(
                &probe,
                StateAction::Operation(OperationExitAction::Continue),
            )
            .expect_err("continue must be blocked under conflict");
            assert_eq!(continue_err.code, AppErrorCode::RepoConflict);

            if !expected_can_skip {
                let skip_err = validate_state_action(
                    &probe,
                    StateAction::Operation(OperationExitAction::Skip),
                )
                .expect_err("merge must never allow skip");
                assert_eq!(skip_err.code, AppErrorCode::InvalidInput);
            }

            // 真实执行 Abort 出口退出冲突态
            let (handle, snap) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open conflict repo");
            let aborted = execute_operation_exit(
                &handle,
                OperationExitRequest::new(
                    OperationExitAction::Abort,
                    format!("op-a03-abort-{idx}"),
                )
                .with_expected_versions(Some(snap.state_version), Some(snap.index_version)),
                None,
            )
            .await
            .expect("abort conflict operation must succeed");
            assert_eq!(aborted.operation_kind, RepoOperationKind::None);
            assert_eq!(aborted.conflict_count, 0);
        }
    });
}

// ============================================================================
// a04: 路径别名规范化并发打开、单仓串行写队列、index.lock 拒删与 StaleState
// ============================================================================
#[test]
fn a04_path_alias_canonicalization_serial_queue_index_lock_and_stale_state() {
    let repo = FixtureRepo::normal_repo(2026_4001);
    let locked_repo = FixtureRepo::with_index_lock(2026_4002);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let manager = Arc::new(RepoManager::new(EnvFixState::new()));

        // 1. 同仓不同路径形态（根目录 / 子目录 / 带 `.` 路径）并发打开收敛为同一句柄与写队列
        let root_path = repo.path().to_path_buf();
        let sub_path = repo.path().join("src");
        let dot_path = repo.path().join(".");

        let m1 = Arc::clone(&manager);
        let m2 = Arc::clone(&manager);
        let m3 = Arc::clone(&manager);
        let t1 = tokio::spawn(async move { m1.open_repo_handle(&root_path, None).await });
        let t2 = tokio::spawn(async move { m2.open_repo_handle(&sub_path, None).await });
        let t3 = tokio::spawn(async move { m3.open_repo_handle(&dot_path, None).await });

        let (h1, s1) = t1.await.expect("join t1").expect("open root");
        let (h2, s2) = t2.await.expect("join t2").expect("open subdir");
        let (h3, s3) = t3.await.expect("join t3").expect("open dot alias");

        assert_eq!(s1.repo_id, s2.repo_id);
        assert_eq!(s1.repo_id, s3.repo_id);
        assert!(
            Arc::ptr_eq(&h1, &h2),
            "aliases must share identical RepoHandle"
        );
        assert!(
            Arc::ptr_eq(&h1, &h3),
            "aliases must share identical RepoHandle"
        );

        // 2. 单仓串行写队列验证：并发发起两次写入，最大并发度严格 <= 1
        let active_writes = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));

        let wh1 = Arc::clone(&h1);
        let aw1 = Arc::clone(&active_writes);
        let mc1 = Arc::clone(&max_concurrent);
        let w1 = tokio::spawn(async move {
            wh1.execute_write(
                WriteOpRequest::new("op-a04-serial-1"),
                None,
                move |_ctx| async move {
                    let cur = aw1.fetch_add(1, Ordering::SeqCst) + 1;
                    mc1.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    aw1.fetch_sub(1, Ordering::SeqCst);
                    Ok::<u32, turret_lib::ipc::AppError>(1)
                },
            )
            .await
        });

        let wh2 = Arc::clone(&h2);
        let aw2 = Arc::clone(&active_writes);
        let mc2 = Arc::clone(&max_concurrent);
        let w2 = tokio::spawn(async move {
            wh2.execute_write(
                WriteOpRequest::new("op-a04-serial-2"),
                None,
                move |_ctx| async move {
                    let cur = aw2.fetch_add(1, Ordering::SeqCst) + 1;
                    mc2.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    aw2.fetch_sub(1, Ordering::SeqCst);
                    Ok::<u32, turret_lib::ipc::AppError>(2)
                },
            )
            .await
        });

        let out1 = w1.await.expect("join w1").expect("serial write 1 ok");
        let out2 = w2.await.expect("join w2").expect("serial write 2 ok");
        assert_eq!(
            max_concurrent.load(Ordering::SeqCst),
            1,
            "per-repo write queue must strictly serialize concurrent writes"
        );
        assert_ne!(out1.snapshot.state_version, out2.snapshot.state_version);

        // 3. 过期版本号触发 StaleState 拒收并回传最新版本号
        let (cur_state, cur_index) = h1.current_versions();
        let stale_err = h1
            .execute_write(
                WriteOpRequest::new("op-a04-stale")
                    .with_expected_versions(Some(cur_state.saturating_sub(1)), Some(cur_index)),
                None,
                |_ctx| async move { Ok::<(), turret_lib::ipc::AppError>(()) },
            )
            .await
            .expect_err("stale expected_state_version must be rejected");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_err.latest_state_version, Some(cur_state));
        assert_eq!(stale_err.latest_index_version, Some(cur_index));

        // 4. 外部 index.lock 返回 ExternalLock 且绝不自动删除锁文件
        let lock_path = locked_repo.path().join(".git").join("index.lock");
        assert!(lock_path.is_file());
        let (lock_handle, lock_snap) = manager
            .open_repo_handle(locked_repo.path(), None)
            .await
            .expect("open repo with index.lock");
        let lock_err = lock_handle
            .execute_write(
                WriteOpRequest::new("op-a04-locked").with_expected_versions(
                    Some(lock_snap.state_version),
                    Some(lock_snap.index_version),
                ),
                None,
                |_ctx| async move { Ok::<(), turret_lib::ipc::AppError>(()) },
            )
            .await
            .expect_err("write must fail with ExternalLock when index.lock exists");
        assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
        assert!(lock_err.retryable);
        assert!(
            lock_path.is_file(),
            "External index.lock must NEVER be deleted automatically"
        );
    });
}

// ============================================================================
// a05: RepoWatcher 定向监听（排除 objects/、不漏报已追踪被忽略文件）与只读不改 index
// ============================================================================
#[test]
fn a05_watcher_targeted_classification_tracked_ignored_and_readonly_index() {
    let repo = FixtureRepo::normal_repo(2026_5001);
    // 构造 .gitignore 覆盖 dist/ 但同时强制追踪 dist/tracked.js，检验不漏报已追踪被 ignore/噪声目录文件
    repo.try_write_repo_file(".gitignore", b"dist/\nnode_modules/\n")
        .expect("write .gitignore");
    repo.try_write_repo_file("dist/tracked.js", b"export const v = 1;\n")
        .expect("write dist/tracked.js");
    run_git_ok(&repo, &["add", ".gitignore"]);
    run_git_ok(&repo, &["add", "-f", "dist/tracked.js"]);
    run_git_ok(&repo, &["commit", "-m", "chore: add tracked ignored file"]);

    let index_before = read_git_index_bytes(&repo);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, _snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open watcher repo");

        // 1. 静态路径分类校验
        assert_eq!(
            classify_watched_path(
                handle.worktree_root(),
                handle.git_dir(),
                handle.common_dir(),
                &handle.git_dir().join("HEAD"),
            ),
            WatchedPathClass::GitMetadata
        );
        assert_eq!(
            classify_watched_path(
                handle.worktree_root(),
                handle.git_dir(),
                handle.common_dir(),
                &handle.git_dir().join("objects").join("aa").join("bbccdd"),
            ),
            WatchedPathClass::IgnoredObjects
        );
        assert_eq!(
            classify_watched_path(
                handle.worktree_root(),
                handle.git_dir(),
                handle.common_dir(),
                &handle.worktree_root().join("node_modules").join("a.js"),
            ),
            WatchedPathClass::IgnoredNoiseDir
        );
        assert_eq!(
            classify_watched_path(
                handle.worktree_root(),
                handle.git_dir(),
                handle.common_dir(),
                &handle.worktree_root().join("src").join("lib.rs"),
            ),
            WatchedPathClass::Worktree
        );

        // 2. 启动定向监听器并注入混合信号（objects/、未追踪噪声目录、已追踪噪声目录文件）
        let watcher = RepoWatcher::start(
            Arc::clone(&handle),
            WatchConfig {
                poll_interval: Duration::from_millis(500),
                debounce_window: Duration::from_millis(40),
                max_debounce_wait: Duration::from_millis(120),
                storm_coalesce_threshold: 8,
            },
        )
        .expect("start RepoWatcher");

        watcher.notify_raw_paths(vec![
            handle.git_dir().join("objects").join("01").join("deadbeef"),
            handle
                .worktree_root()
                .join("node_modules")
                .join("untracked.js"),
            handle.worktree_root().join("dist").join("tracked.js"),
        ]);

        let metrics = watcher.metrics();
        assert_eq!(metrics.ignored_objects_events, 1);
        assert_eq!(metrics.ignored_noise_dir_events, 1);
        assert_eq!(
            metrics.accepted_events, 1,
            "tracked file inside ignored/noise directory must NOT be dropped"
        );

        // 修改被忽略但已追踪的文件并触发冲洗刷新，验证状态变化能被捕获
        repo.try_write_repo_file("dist/tracked.js", b"export const v = 2;\n")
            .expect("modify dist/tracked.js");
        let flushed = watcher.flush().await.expect("flush watcher");
        assert!(
            flushed
                .files
                .iter()
                .any(|f| f.repo_path == "dist/tracked.js"
                    && f.worktree_status == FileChangeStatus::Modified),
            "tracked ignored file modification must appear in snapshot"
        );

        watcher.stop_and_wait().await;
    });

    assert_eq!(
        read_git_index_bytes(&repo),
        index_before,
        "readonly watcher & refresh must NEVER mutate .git/index"
    );
}

// ============================================================================
// a06: 部分暂存往返（同文件半选态）与 Unborn 空仓撤暂存
// ============================================================================
#[test]
fn a06_partial_staged_roundtrip_and_unborn_unstage() {
    let partial_repo = FixtureRepo::partial_staged(2026_6001);
    let unborn_repo = FixtureRepo::empty_unborn(2026_6002);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        // 1. 半选态识别、撤暂存保工作区字节、再暂存闭环
        let (handle, snap) = manager
            .open_repo_handle(partial_repo.path(), None)
            .await
            .expect("open partial_staged repo");
        let partial_entry = snap
            .files
            .iter()
            .find(|e| e.repo_path == "partial.txt")
            .expect("partial.txt entry");
        assert!(is_partially_staged(partial_entry));
        assert_eq!(partial_entry.index_status, FileChangeStatus::Modified);
        assert_eq!(partial_entry.worktree_status, FileChangeStatus::Modified);

        let wt_before_unstage =
            fs::read(partial_repo.path().join("partial.txt")).expect("read partial.txt");
        let after_unstage = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["partial.txt".to_string()],
                operation_id: "op-a06-unstage-partial".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
            None,
        )
        .await
        .expect("unstage partial.txt");
        assert_eq!(
            fs::read(partial_repo.path().join("partial.txt")).expect("read partial.txt after"),
            wt_before_unstage,
            "unstage must never alter working tree bytes"
        );
        let entry_after_unstage = after_unstage
            .files
            .iter()
            .find(|e| e.repo_path == "partial.txt")
            .expect("partial.txt after unstage");
        assert_eq!(
            entry_after_unstage.index_status,
            FileChangeStatus::Unmodified
        );
        assert_eq!(
            entry_after_unstage.worktree_status,
            FileChangeStatus::Modified
        );

        let after_restage = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: after_unstage.repo_id.clone(),
                paths: vec!["partial.txt".to_string()],
                operation_id: "op-a06-restage-partial".to_string(),
                expected_state_version: after_unstage.state_version,
                expected_index_version: after_unstage.index_version,
            },
            None,
        )
        .await
        .expect("restage partial.txt");
        let entry_after_restage = after_restage
            .files
            .iter()
            .find(|e| e.repo_path == "partial.txt")
            .expect("partial.txt after restage");
        assert_eq!(entry_after_restage.index_status, FileChangeStatus::Modified);
        assert_eq!(
            entry_after_restage.worktree_status,
            FileChangeStatus::Unmodified
        );

        // 2. Unborn 空仓半选后撤暂存（走 update-index --force-remove 且保留工作区）
        unborn_repo
            .try_write_repo_file("draft.txt", b"staged v1\n")
            .expect("write draft.txt");
        let (u_handle, u_snap) = manager
            .open_repo_handle(unborn_repo.path(), None)
            .await
            .expect("open unborn repo");
        let u_staged = stage_paths(
            &u_handle,
            StagePathsRequest {
                repo_id: u_snap.repo_id.clone(),
                paths: vec!["draft.txt".to_string()],
                operation_id: "op-a06-unborn-stage".to_string(),
                expected_state_version: u_snap.state_version,
                expected_index_version: u_snap.index_version,
            },
            None,
        )
        .await
        .expect("stage draft.txt on unborn");

        unborn_repo
            .try_write_repo_file("draft.txt", b"worktree v2\n")
            .expect("modify draft.txt in worktree");
        let u_refreshed = u_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh unborn half-staged");
        assert!(u_refreshed
            .files
            .iter()
            .any(|f| f.repo_path == "draft.txt" && is_partially_staged(f)));

        let u_unstaged = unstage_paths(
            &u_handle,
            UnstagePathsRequest {
                repo_id: u_staged.repo_id.clone(),
                paths: vec!["draft.txt".to_string()],
                operation_id: "op-a06-unborn-unstage".to_string(),
                expected_state_version: u_refreshed.state_version,
                expected_index_version: u_refreshed.index_version,
            },
            None,
        )
        .await
        .expect("unstage draft.txt on unborn");
        assert_eq!(
            fs::read(unborn_repo.path().join("draft.txt")).expect("read draft.txt"),
            b"worktree v2\n"
        );
        let u_entry = u_unstaged
            .files
            .iter()
            .find(|f| f.repo_path == "draft.txt")
            .expect("draft.txt untracked entry");
        assert_eq!(u_entry.index_status, FileChangeStatus::Untracked);
        assert_eq!(u_entry.worktree_status, FileChangeStatus::Untracked);
    });
}

// ============================================================================
// a07: A->B->C 三版本双基准 Diff、忽略空白与版本/requestId 校验
// ============================================================================
#[test]
fn a07_three_version_dual_basis_diff_ignore_whitespace_and_stale_guard() {
    let repo = FixtureRepo::normal_repo(2026_7001);
    // HEAD = A（同时提交 ws.txt 基线）
    repo.try_write_repo_file("tri.txt", b"alpha\nversion A\nindent_line\n")
        .expect("write version A");
    repo.try_write_repo_file("ws.txt", b"const x = 1;\n")
        .expect("write ws base");
    run_git_ok(&repo, &["add", "tri.txt", "ws.txt"]);
    run_git_ok(&repo, &["commit", "-m", "chore: tri version A and ws base"]);

    // Index = B
    repo.try_write_repo_file("tri.txt", b"alpha\nversion B\nindent_line\n")
        .expect("write version B");
    run_git_ok(&repo, &["add", "tri.txt"]);

    // Worktree = C，同时对 ws.txt 仅引入空白变化
    repo.try_write_repo_file("tri.txt", b"alpha\nversion C\nindent_line\n")
        .expect("write version C");
    repo.try_write_repo_file("ws.txt", b"const   x   =   1;   \n")
        .expect("worktree ws whitespace only");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open tri repo");

        // Staged = HEAD(A) -> Index(B)
        let staged = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "tri.txt",
                DiffBasis::Staged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a07-staged",
            ),
        )
        .await
        .expect("staged diff");
        assert_eq!(staged.kind, DiffKind::Text);
        assert_eq!(staged.basis, DiffBasis::Staged);
        assert_eq!(staged.request_id.as_deref(), Some("req-a07-staged"));
        assert!(staged.lines.iter().any(|l| l.content.contains("version B")));
        assert!(!staged.lines.iter().any(|l| l.content.contains("version C")));

        // Unstaged = Index(B) -> Worktree(C)
        let unstaged = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "tri.txt",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a07-unstaged",
            ),
        )
        .await
        .expect("unstaged diff");
        assert_eq!(unstaged.kind, DiffKind::Text);
        assert_eq!(unstaged.basis, DiffBasis::Unstaged);
        assert_eq!(unstaged.request_id.as_deref(), Some("req-a07-unstaged"));
        assert!(unstaged
            .lines
            .iter()
            .any(|l| l.content.contains("version C")));
        assert!(!unstaged
            .lines
            .iter()
            .any(|l| l.content.contains("version A")));

        // 忽略空白对比
        let ws_raw = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "ws.txt",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a07-ws-false",
            ),
        )
        .await
        .expect("ws diff raw");
        assert!(!ws_raw.lines.is_empty());

        let ws_ignored = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "ws.txt",
                DiffBasis::Unstaged,
                true,
                snap.state_version,
                snap.index_version,
                "req-a07-ws-true",
            ),
        )
        .await
        .expect("ws diff ignore_whitespace");
        assert!(ws_ignored.ignore_whitespace);
        assert!(
            ws_ignored.lines.is_empty(),
            "ignore_whitespace=true should suppress pure whitespace diff"
        );

        // 过期版本返回 StaleState
        let stale_err = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "tri.txt",
                DiffBasis::Staged,
                false,
                snap.state_version + 1,
                snap.index_version,
                "req-a07-stale",
            ),
        )
        .await
        .expect_err("stale diff version must return StaleState");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
    });
}

// ============================================================================
// a08: 三阈值摘要模式、按块展开完整性、Binary 与 LFS 指针只读兜底
// ============================================================================
#[test]
fn a08_diff_three_thresholds_chunk_expansion_binary_and_lfs_readonly() {
    let repo = FixtureRepo::normal_repo(2026_8001);

    // 1. 超过 MAX_DIFF_LINES (3000)
    let mut many_lines = String::new();
    for idx in 0..(MAX_DIFF_LINES + 120) {
        many_lines.push_str(&format!("line_{idx:05}\n"));
    }
    repo.try_write_repo_file("thresholds/many_lines.txt", many_lines.as_bytes())
        .expect("write many_lines.txt");

    // 2. 超过 MAX_DIFF_BYTES (512 KiB) 但行数 <= 3000 且单行 <= 2000
    let mut big_bytes = String::new();
    let row_pad = "b".repeat(1_024);
    for idx in 0..560 {
        big_bytes.push_str(&format!("b_{idx:03}_{row_pad}\n"));
    }
    assert!(big_bytes.len() > MAX_DIFF_BYTES);
    repo.try_write_repo_file("thresholds/big_bytes.txt", big_bytes.as_bytes())
        .expect("write big_bytes.txt");

    // 3. 超过 MAX_DIFF_LINE_CHARS (2000 Unicode 标量值)
    let long_line = format!("🚀{}\n", "c".repeat(MAX_DIFF_LINE_CHARS + 50));
    repo.try_write_repo_file("thresholds/long_line.min.js", long_line.as_bytes())
        .expect("write long_line.min.js");

    // 4. Binary 文件
    repo.try_write_repo_file(
        "thresholds/blob.bin",
        &[0x00, 0x01, 0x02, 0xFF, 0xFE, 0x00, 0x42, 0x7F],
    )
    .expect("write blob.bin");

    // 5. Git LFS 指针与属性配置（纯只读兜底，无需系统安装 git-lfs）
    repo.try_write_repo_file(
        ".gitattributes",
        b"*.lfs filter=lfs diff=lfs merge=lfs -text\n",
    )
    .expect("write .gitattributes");
    let lfs_v1 = concat!(
        "version https://git-lfs.github.com/spec/v1\n",
        "oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n",
        "size 12345\n",
    );
    repo.try_write_repo_file("thresholds/asset.lfs", lfs_v1.as_bytes())
        .expect("write asset.lfs v1");
    run_git_ok(&repo, &["add", ".gitattributes", "thresholds/asset.lfs"]);
    run_git_ok(&repo, &["commit", "-m", "chore: seed lfs pointer"]);

    let lfs_v2 = concat!(
        "version https://git-lfs.github.com/spec/v1\n",
        "oid sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\n",
        "size 23456\n",
    );
    repo.try_write_repo_file("thresholds/asset.lfs", lfs_v2.as_bytes())
        .expect("write asset.lfs v2");

    let index_before = read_git_index_bytes(&repo);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open thresholds repo");

        // MaxLines 摘要与按块展开完整性
        let lines_summary = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "thresholds/many_lines.txt",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a08-lines",
            ),
        )
        .await
        .expect("read many_lines summary");
        assert!(lines_summary.summary_only);
        assert!(lines_summary
            .truncated_reasons
            .contains(&DiffTruncatedReason::MaxLines));
        assert!(lines_summary.lines.is_empty());
        assert!(lines_summary.chunks.len() > 1);

        let mut expanded_total_lines = 0usize;
        let mut expected_offset = 0usize;
        for slice in &lines_summary.chunks {
            assert!(slice.line_count <= DIFF_CHUNK_MAX_LINES);
            assert!(slice.byte_size <= DIFF_CHUNK_MAX_BYTES);
            assert_eq!(slice.offset_lines, expected_offset);
            expected_offset += slice.line_count;

            let mut chunk_req = make_diff_req(
                &snap.repo_id,
                "thresholds/many_lines.txt",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                &format!("req-a08-chunk-{}-{}", slice.hunk_index, slice.chunk_index),
            );
            chunk_req.hunk_index = Some(slice.hunk_index);
            chunk_req.chunk_index = Some(slice.chunk_index);
            let chunk_resp = read_file_diff(&handle, chunk_req)
                .await
                .expect("expand chunk");
            assert_eq!(chunk_resp.lines.len(), slice.line_count);
            assert_eq!(chunk_resp.chunk_index, slice.chunk_index);
            expanded_total_lines += chunk_resp.lines.len();
        }
        assert_eq!(expanded_total_lines, lines_summary.total_lines);

        // MaxBytes 摘要
        let bytes_summary = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "thresholds/big_bytes.txt",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a08-bytes",
            ),
        )
        .await
        .expect("read big_bytes summary");
        assert!(bytes_summary.summary_only);
        assert!(bytes_summary
            .truncated_reasons
            .contains(&DiffTruncatedReason::MaxBytes));

        // MaxLineChars 摘要
        let chars_summary = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "thresholds/long_line.min.js",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a08-chars",
            ),
        )
        .await
        .expect("read long_line summary");
        assert!(chars_summary.summary_only);
        assert!(chars_summary
            .truncated_reasons
            .contains(&DiffTruncatedReason::MaxLineChars));

        // Binary 文件只读兜底
        let bin_diff = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "thresholds/blob.bin",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a08-bin",
            ),
        )
        .await
        .expect("read binary diff");
        assert_eq!(bin_diff.kind, DiffKind::Binary);
        assert!(bin_diff.lines.is_empty());
        assert!(bin_diff.content_text.is_some());

        // LFS 指针纯只读读取（不触发 filter 失败且不改写 index）
        let lfs_diff = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "thresholds/asset.lfs",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a08-lfs",
            ),
        )
        .await
        .expect("read lfs pointer diff readonly");
        assert!(
            lfs_diff.kind == DiffKind::Text || lfs_diff.kind == DiffKind::Binary,
            "LFS pointer readonly diff must produce safe structured output"
        );
    });

    assert_eq!(
        read_git_index_bytes(&repo),
        index_before,
        "readonly threshold/binary/LFS diff must never mutate .git/index"
    );
}

// ============================================================================
// a09: 长标题多段正文提交、pre-commit 改 Index 重扫、commit-msg 与 --no-verify
// ============================================================================
#[test]
fn a09_long_subject_multiline_body_commit_hooks_and_no_verify() {
    let normal_repo = FixtureRepo::normal_repo(2026_9001);
    normal_repo
        .verify_isolated_local_config()
        .expect("a09 normal_repo must isolate signing and hooks config");
    normal_repo
        .try_write_repo_file("story.txt", b"full commit message test\n")
        .expect("write story.txt");
    run_git_ok(&normal_repo, &["add", "story.txt"]);

    let pre_commit_repo =
        FixtureRepo::with_hook(2026_9002, FixtureHookKind::PreCommitModifyIndexAndReject);
    let commit_msg_repo = FixtureRepo::with_hook(2026_9003, FixtureHookKind::CommitMsgReject);
    pre_commit_repo
        .verify_isolated_local_config()
        .expect("a09 pre_commit_repo must isolate signing and hooks config");
    commit_msg_repo
        .verify_isolated_local_config()
        .expect("a09 commit_msg_repo must isolate signing and hooks config");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        // 1. 长标题（>50字）与多段长正文（>72字/行）原文提交不截断
        let long_subject =
            "feat(acceptance): verify long commit subject exceeding fifty characters without any truncation";
        let long_body = concat!(
            "First paragraph deliberately exceeds seventy-two characters on a single line so we can verify Turret never wraps or truncates commit messages.\n",
            "\n",
            "Second paragraph keeps multiple paragraphs and preserves exact wording verbatim."
        );
        let (n_handle, n_snap) = manager
            .open_repo_handle(normal_repo.path(), None)
            .await
            .expect("open normal repo");
        let n_outcome = commit(
            &n_handle,
            CommitRequest {
                repo_id: n_snap.repo_id.clone(),
                subject: long_subject.to_string(),
                body: long_body.to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-a09-long-msg".to_string(),
                expected_state_version: n_snap.state_version,
                expected_index_version: n_snap.index_version,
            },
            None,
            None,
        )
        .await
        .expect("long commit must succeed");
        assert!(n_outcome.skipped_hooks.is_empty());

        let git_msg_out = run_git_ok(&normal_repo, &["log", "-1", "--format=%B"]);
        let git_msg = String::from_utf8_lossy(&git_msg_out.stdout);
        assert!(git_msg.contains(long_subject));
        assert!(git_msg.contains("First paragraph deliberately exceeds seventy-two characters"));
        assert!(git_msg.contains("Second paragraph keeps multiple paragraphs"));

        // 2. pre-commit Hook 修改 Index 并拒绝提交 -> 返回 HookFailed 并重扫刷新 Index 版本与文件
        let (pc_handle, pc_snap) = manager
            .open_repo_handle(pre_commit_repo.path(), None)
            .await
            .expect("open pre-commit repo");
        let pc_err = commit(
            &pc_handle,
            CommitRequest {
                repo_id: pc_snap.repo_id.clone(),
                subject: "feat: trigger pre-commit hook".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-a09-pre-commit".to_string(),
                expected_state_version: pc_snap.state_version,
                expected_index_version: pc_snap.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("pre-commit hook failure must return HookFailed");
        assert_eq!(pc_err.code, AppErrorCode::HookFailed);
        assert!(
            pc_err.latest_index_version.unwrap_or(0) > pc_snap.index_version,
            "pre-commit modifying index must bump index_version on rescan"
        );
        let refreshed_after_hook = pc_handle.latest_snapshot();
        assert!(
            refreshed_after_hook
                .files
                .iter()
                .any(|f| f.repo_path == "hook_generated.txt"
                    && f.index_status == FileChangeStatus::Added),
            "post-hook rescan must capture hook_generated.txt staged by hook"
        );

        // 3. commit-msg Hook 拦截与 --no-verify 显式跳过范围说明
        let (cm_handle, cm_snap) = manager
            .open_repo_handle(commit_msg_repo.path(), None)
            .await
            .expect("open commit-msg repo");
        let cm_err = commit(
            &cm_handle,
            CommitRequest {
                repo_id: cm_snap.repo_id.clone(),
                subject: "feat: rejected by commit-msg".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-a09-cm-reject".to_string(),
                expected_state_version: cm_snap.state_version,
                expected_index_version: cm_snap.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("commit-msg hook must fail without --no-verify");
        assert_eq!(cm_err.code, AppErrorCode::HookFailed);

        let cm_latest = cm_handle.latest_snapshot();
        let no_verify_outcome = commit(
            &cm_handle,
            CommitRequest {
                repo_id: cm_latest.repo_id.clone(),
                subject: "feat: bypass with no-verify".to_string(),
                body: String::new(),
                amend: false,
                no_verify: true,
                operation_id: "op-a09-no-verify".to_string(),
                expected_state_version: cm_latest.state_version,
                expected_index_version: cm_latest.index_version,
            },
            None,
            None,
        )
        .await
        .expect("--no-verify must bypass commit-msg hook");
        assert!(no_verify_outcome
            .skipped_hooks
            .iter()
            .any(|h| h == "pre-commit"));
        assert!(no_verify_outcome
            .skipped_hooks
            .iter()
            .any(|h| h == "commit-msg"));
        assert!(no_verify_outcome.skipped_hooks_note.is_some());
    });
}

// ============================================================================
// a10: AI 上下文范围（仅暂存、空暂存拒绝、预算截断）与 KeychainManager 零回读/脱敏
// ============================================================================
#[test]
fn a10_ai_context_staged_only_empty_reject_budget_truncation_and_keychain_zero_readback() {
    let clean_repo = FixtureRepo::normal_repo(2026_1001);
    let mixed_repo = FixtureRepo::normal_repo(2026_1002);

    // 混合仓库：同时有暂存大改动、未暂存改动与未跟踪私密文件
    let mut staged_payload = String::new();
    for idx in 0..80 {
        staged_payload.push_str(&format!(
            "pub fn staged_item_{idx:02}() -> &'static str {{ \"STAGED_MARKER_{idx:02}\" }}\n"
        ));
    }
    mixed_repo
        .try_write_repo_file("src/staged_only.rs", staged_payload.as_bytes())
        .expect("write staged_only.rs");
    run_git_ok(&mixed_repo, &["add", "src/staged_only.rs"]);
    mixed_repo
        .try_write_repo_file("README.md", b"UNSTAGED_WORKTREE_SECRET_MARKER\n")
        .expect("modify README unstaged");
    mixed_repo
        .try_write_repo_file("untracked_note.txt", b"UNTRACKED_PRIVATE_MARKER\n")
        .expect("write untracked note");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        // 1. 空暂存区必须拒绝生成 AI 上下文
        let (clean_handle, _) = manager
            .open_repo_handle(clean_repo.path(), None)
            .await
            .expect("open clean repo");
        let clean_fixed = clean_handle.latest_fixed_index_snapshot();
        let empty_err = build_ai_commit_context(
            &clean_handle,
            &clean_fixed,
            AiContextOptions::default(),
            None,
        )
        .await
        .expect_err("empty staged changes must be rejected for AI context");
        assert_eq!(empty_err.code, AppErrorCode::InvalidInput);

        // 2. 仅包含暂存变更 + 字符预算截断
        let (mixed_handle, _) = manager
            .open_repo_handle(mixed_repo.path(), None)
            .await
            .expect("open mixed repo");
        let mixed_fixed = mixed_handle.latest_fixed_index_snapshot();
        let budgeted_ctx = build_ai_commit_context(
            &mixed_handle,
            &mixed_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget: 700,
                include_recent_titles: false,
                recent_title_limit: 0,
            },
            None,
        )
        .await
        .expect("build budgeted staged AI context");
        assert_eq!(budgeted_ctx.files.len(), 1);
        assert_eq!(budgeted_ctx.files[0].repo_path, "src/staged_only.rs");
        assert!(budgeted_ctx.truncated);
        assert!(budgeted_ctx.prompt_text.chars().count() <= 700);
        assert!(!budgeted_ctx
            .prompt_text
            .contains("UNSTAGED_WORKTREE_SECRET_MARKER"));
        assert!(!budgeted_ctx
            .prompt_text
            .contains("UNTRACKED_PRIVATE_MARKER"));
    });

    // 3. KeychainManager 非敏感元数据零启动读取、重启恢复、端点绑定护栏、陈旧元数据自愈与脱敏（R2-NEW-P0-01 / R2-NEW-P1-01）
    let meta_dir = ExclusiveTempDir::new("turret-a10-kc-meta").expect("create isolated meta dir");
    let meta_file = meta_dir.path().join(KEYCHAIN_METADATA_FILE_NAME);
    let backend = Arc::new(CountingMemoryKeychain::new());
    let keychain = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        meta_dir.path(),
    );
    assert_eq!(
        backend.get_calls(),
        0,
        "initializing KeychainManager must not read OS keychain"
    );
    assert!(!keychain.is_configured("default").expect("is_configured"));
    assert!(!keychain
        .has_secret_configured("default")
        .expect("has_secret_configured"));
    assert_eq!(
        backend.get_calls(),
        0,
        "startup and settings configuration checks must NEVER call get_secret()"
    );

    let raw_secret = "sk-turret-super-secret-value-998877";
    let secret = SecretString::new(raw_secret);
    assert_eq!(format!("{secret:?}"), "[REDACTED]");
    assert_eq!(format!("{secret}"), "[REDACTED]");

    let private_endpoint = "https://private-a10.example.test/v1/";
    let expected_fp = "https://private-a10.example.test/v1/chat/completions";
    let bound_fp = keychain
        .set_api_key_for_endpoint("default", secret, private_endpoint)
        .expect("set_api_key_for_endpoint should succeed");
    assert_eq!(bound_fp, expected_fp);
    assert!(keychain.is_configured("default").expect("configured true"));
    assert_eq!(
        backend.get_calls(),
        0,
        "set_api_key_for_endpoint + is_configured must keep 0 get_secret calls"
    );
    let persisted_meta = fs::read_to_string(&meta_file).expect("read persisted metadata file");
    assert!(!persisted_meta.contains(raw_secret));
    assert!(persisted_meta.contains(expected_fp));

    // 模拟应用重启新建 KeychainManager：通过非敏感元数据恢复配置态与绑定端点，全程严格 0 次调用 get_secret()
    let restarted_keychain = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        meta_dir.path(),
    );
    assert_eq!(
        backend.get_calls(),
        0,
        "restarted KeychainManager construction must remain zero-read"
    );
    assert!(restarted_keychain
        .is_configured("default")
        .expect("restarted is_configured should recover from non-sensitive metadata"));
    assert!(restarted_keychain
        .has_secret_configured("default")
        .expect("restarted has_secret_configured should stay zero-read"));
    assert_eq!(
        restarted_keychain
            .secret_metadata("default")
            .expect("secret_metadata"),
        SecretAccountMetadata {
            configured: true,
            bound_endpoint_fingerprint: Some(expected_fp.to_string()),
        }
    );
    assert_eq!(
        backend.get_calls(),
        0,
        "restarted status checks must NEVER call get_secret()"
    );

    // 端点不匹配（例如设置恢复失败回落默认端点）必须拒绝生成且 0 次调用 get_secret()
    let mismatch_err = restarted_keychain
        .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
        .expect_err("endpoint mismatch must be rejected before reading keychain");
    assert_eq!(mismatch_err.code, AppErrorCode::AuthFailed);
    assert_eq!(
        mismatch_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some("ai_endpoint_binding_mismatch")
    );
    assert_eq!(backend.get_calls(), 0);

    // 仅在端点匹配且实际触发生成时，才首次按需调用 get_secret() 读取真实密钥并缓存
    let resolved = restarted_keychain
        .resolve_api_key_for_endpoint("default", "https://PRIVATE-A10.EXAMPLE.TEST:443/v1")
        .expect("first matching generation must resolve secret on demand");
    assert_eq!(resolved.expose_secret(), raw_secret);
    assert_eq!(backend.get_calls(), 1);
    let cached_again = restarted_keychain
        .resolve_api_key_for_endpoint("default", private_endpoint)
        .expect("subsequent generation within TTL should hit cache");
    assert_eq!(cached_again.expose_secret(), raw_secret);
    assert_eq!(backend.get_calls(), 1);

    // 外部删除底层系统密钥后重启：启动查询仍 0 次读取，首次生成返回清晰未配置错误并自愈清理陈旧元数据
    backend
        .delete_secret(KEYCHAIN_SERVICE, "default")
        .expect("simulate external deletion in OS keychain");
    let restarted_after_del = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        meta_dir.path(),
    );
    assert!(restarted_after_del.is_configured("default").unwrap());
    assert_eq!(backend.get_calls(), 1);
    let missing_err = restarted_after_del
        .resolve_api_key_for_endpoint("default", private_endpoint)
        .expect_err("externally deleted secret must fail cleanly on generation");
    assert_eq!(missing_err.code, AppErrorCode::AuthFailed);
    assert_eq!(
        missing_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some("keychain_missing")
    );
    assert_eq!(
        missing_err
            .details
            .as_ref()
            .and_then(|d| d.get("staleMetadataCleared"))
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(backend.get_calls(), 2);
    assert!(!restarted_after_del.is_configured("default").unwrap());
    assert_eq!(backend.get_calls(), 2);

    let diag = sanitize_keychain_diagnostic(
        &format!("Authorization: Bearer {raw_secret} TURRET_API_KEY=\"{raw_secret}\""),
        &[raw_secret],
    );
    assert!(!diag.contains(raw_secret));
    let generic_diag = sanitize_diagnostic(&format!("failed with https://u:{raw_secret}@host/v1"));
    assert!(!generic_diag.contains(raw_secret));
}

// ============================================================================
// a11: AI Base URL 规范化/SSRF 防护、Mock SSE UTF-8 分帧/围栏解析与空闲超时
// ============================================================================
#[test]
fn a11_ai_base_url_normalization_ssrf_sse_utf8_fence_and_timeout() {
    // 1. Base URL 规范化与非本地明文/非法格式拦截
    assert_eq!(
        normalize_chat_completions_url("https://api.example.com").expect("normalize root"),
        "https://api.example.com/v1/chat/completions"
    );
    assert_eq!(
        normalize_chat_completions_url("https://api.example.com/v1/").expect("normalize v1"),
        "https://api.example.com/v1/chat/completions"
    );
    assert_eq!(
        normalize_chat_completions_url("http://127.0.0.1:11434/v1").expect("loopback http ok"),
        "http://127.0.0.1:11434/v1/chat/completions"
    );

    for bad_url in [
        "http://remote.example.com/v1",
        "https://user:pass@api.example.com/v1",
        "https://api.example.com/v1?api_key=leak",
        "https://api.example.com/v1#frag",
        "file:///etc/passwd",
        "ftp://api.example.com/v1",
        "http://2130706433/v1",
    ] {
        let err = normalize_chat_completions_url(bad_url)
            .expect_err(&format!("unsafe URL must be rejected: {bad_url}"));
        assert_eq!(err.code, AppErrorCode::InvalidInput, "bad_url={bad_url}");
    }

    // 2. 围栏剥离与 Commit Message 拆分
    let fenced = "```gitcommit\nfeat(sync): 修复跨端同步边界🚀\n\n- 保留中文与 Emoji\n```";
    assert_eq!(
        strip_outer_commit_fence(fenced),
        "feat(sync): 修复跨端同步边界🚀\n\n- 保留中文与 Emoji"
    );
    let parsed_direct = parse_commit_message(fenced);
    assert_eq!(parsed_direct.subject, "feat(sync): 修复跨端同步边界🚀");
    assert_eq!(parsed_direct.body, "- 保留中文与 Emoji");

    // 3. 离线 Mock SSE：UTF-8 多字节跨分片切断 + 代码围栏 + 空闲超时
    let repo = FixtureRepo::normal_repo(2026_1101);
    repo.try_write_repo_file("src/sse_case.rs", b"pub const SSE_OK: bool = true;\n")
        .expect("write sse_case.rs");
    run_git_ok(&repo, &["add", "src/sse_case.rs"]);

    let split_sse_payload = format!(
        "{}{}{}",
        make_sse_chunk("```gitcommit\nfeat(sync): 修复跨端同步边界🚀\n\n"),
        make_sse_chunk("- 跨 UTF-8 字节边界分帧重组\n```"),
        "data: [DONE]\n\n"
    );
    let utf8_script =
        SseScript::new().push_split_str(&split_sse_payload, &[3, 2, 1, 5, 7], Duration::ZERO);
    let timeout_script = SseScript::new()
        .push_chunk_str(&make_sse_chunk("chore(wip): hanging "), Duration::ZERO)
        .with_hang_after_chunks(true)
        .with_io_timeout(Duration::from_secs(3));

    let server = MockSseServer::start_sequence(vec![utf8_script, timeout_script])
        .expect("start MockSseServer");

    let backend = Arc::new(CountingMemoryKeychain::new());
    let keychain = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-a11-local-test-secret"),
            &server.url("/v1"),
        )
        .expect("seed key bound to local mock SSE endpoint");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open a11 repo");
        let fixed = handle.latest_fixed_index_snapshot();
        let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
            .await
            .expect("build context");

        let cfg = AiClientConfig {
            base_url: server.url("/v1"),
            model: "local-mock-model".to_string(),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            keychain_account: "default".to_string(),
            ..AiClientConfig::default()
        };

        let frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let result = stream_commit_message(
            &cfg,
            &AiStreamIdentity {
                request_id: "a11-req-utf8".to_string(),
                operation_id: "a11-op-utf8".to_string(),
                repo_id: snap.repo_id.clone(),
                index_version: snap.index_version,
                draft_revision: 1,
            },
            &ctx,
            &keychain,
            AiCancelHandle::new(),
            snap.state_version,
            move |frame| {
                frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect("split UTF-8 SSE must decode cleanly");
        assert_eq!(result.parsed.subject, "feat(sync): 修复跨端同步边界🚀");
        assert_eq!(result.parsed.body, "- 跨 UTF-8 字节边界分帧重组");

        // 空闲超时触发可重试错误与唯一 Failed 终态帧
        let timeout_cfg = AiClientConfig {
            idle_timeout_ms: 150,
            ..cfg
        };
        let timeout_frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let timeout_frames_cb = Arc::clone(&timeout_frames);
        let timeout_err = stream_commit_message(
            &timeout_cfg,
            &AiStreamIdentity {
                request_id: "a11-req-timeout".to_string(),
                operation_id: "a11-op-timeout".to_string(),
                repo_id: snap.repo_id.clone(),
                index_version: snap.index_version,
                draft_revision: 2,
            },
            &ctx,
            &keychain,
            AiCancelHandle::new(),
            snap.state_version,
            move |frame| {
                timeout_frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect_err("hanging stream must fail on idle_timeout_ms");
        assert_eq!(timeout_err.code, AppErrorCode::IoError);
        assert!(timeout_err.retryable);
        let captured_timeout = timeout_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(matches!(
            captured_timeout.last(),
            Some(IpcStreamFrame::Failed { .. })
        ));
    });
}

// ============================================================================
// a12: AI 取消竞态（首帧前提前取消 + 流中取消）与 request_id / index_version / HEAD 校验
// ============================================================================
#[test]
fn a12_ai_cancel_race_pre_first_frame_mid_stream_and_identity_guards() {
    let repo = FixtureRepo::normal_repo(2026_1201);
    repo.try_write_repo_file("src/cancel_case.rs", b"pub const CANCEL: u32 = 1;\n")
        .expect("write cancel_case.rs");
    run_git_ok(&repo, &["add", "src/cancel_case.rs"]);

    let hang_script = SseScript::new()
        .push_chunk_str(
            &make_sse_chunk("feat(ai): streaming delta "),
            Duration::ZERO,
        )
        .with_hang_after_chunks(true)
        .with_io_timeout(Duration::from_secs(5));
    let server = MockSseServer::start_sequence(vec![hang_script]).expect("start SSE server");

    let backend = Arc::new(CountingMemoryKeychain::new());
    let keychain = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-a12-cancel-test-key"),
            &server.url("/v1"),
        )
        .expect("seed key bound to local mock SSE endpoint");

    let cfg = AiClientConfig {
        base_url: server.url("/v1"),
        model: "local-mock-model".to_string(),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 3_000,
        keychain_account: "default".to_string(),
        ..AiClientConfig::default()
    };

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo via commands");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        // 1. 首帧前提前取消：cancel 先于 generate 到达，零 HTTP 流量，唯一 Cancelled 帧
        let pre_req_id = "a12-pre-cancel-001".to_string();
        assert_eq!(
            cancel_ai_generation_with_status(&pre_req_id).expect("pre-cancel ok"),
            AiCancelStatus::RecordedPreCancel
        );
        let pre_frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let pre_frames_cb = Arc::clone(&pre_frames);
        let pre_err = commands::ai_generate_commit_message_with_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: pre_req_id.clone(),
                operation_id: "op-a12-pre".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &cfg,
            AiContextOptions::default(),
            &keychain,
            move |frame| {
                pre_frames_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame);
            },
        )
        .await
        .expect_err("pre-cancelled request must abort immediately");
        assert_eq!(pre_err.code, AppErrorCode::Cancelled);
        assert!(server.recorded_requests().is_empty());
        assert_eq!(
            pre_frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1
        );

        // 2. 身份校验：过期 index_version / 错误 base_oid / 空 request_id 拒收且零网络请求
        let stale_idx_err = commands::ai_generate_commit_message_with_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "a12-stale-idx".to_string(),
                operation_id: "op-a12-stale-idx".to_string(),
                index_version: snap.index_version + 1,
                commit_mode: AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &cfg,
            AiContextOptions::default(),
            &keychain,
            |_| {},
        )
        .await
        .expect_err("stale index_version must fail");
        assert_eq!(stale_idx_err.code, AppErrorCode::StaleState);

        let bad_head_err = commands::ai_generate_commit_message_with_sink(
            AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "a12-bad-head".to_string(),
                operation_id: "op-a12-bad-head".to_string(),
                index_version: snap.index_version,
                commit_mode: AiCommitMode::Normal,
                base_oid: Some("0000000000000000000000000000000000000000".to_string()),
                draft_revision: 1,
                config_version: None,
                expected_base_url: None,
                expected_model: None,
            },
            &cfg,
            AiContextOptions::default(),
            &keychain,
            |_| {},
        )
        .await
        .expect_err("wrong HEAD base_oid must fail");
        assert_eq!(bad_head_err.code, AppErrorCode::StaleState);
        assert!(server.recorded_requests().is_empty());

        // 3. 流中取消：收到首条 Delta 后调用 commands::ai_cancel_generation，服务端断开，活跃会话表清空
        let mid_req_id = "a12-mid-cancel-001".to_string();
        let mid_frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let mid_frames_cb = Arc::clone(&mid_frames);
        let req_clone = AiGenerateCommitRequest {
            repo_id: snap.repo_id.clone(),
            request_id: mid_req_id.clone(),
            operation_id: "op-a12-mid".to_string(),
            index_version: snap.index_version,
            commit_mode: AiCommitMode::Normal,
            base_oid: snap.head_oid.clone(),
            draft_revision: 2,
            config_version: None,
            expected_base_url: None,
            expected_model: None,
        };
        let cfg_clone = cfg.clone();
        let task = tokio::spawn(async move {
            commands::ai_generate_commit_message_with_sink(
                req_clone,
                &cfg_clone,
                AiContextOptions::default(),
                &keychain,
                move |frame| {
                    mid_frames_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                },
            )
            .await
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let saw_delta = mid_frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|f| matches!(f, IpcStreamFrame::Delta { .. }));
            if saw_delta && shared_ai_session_registry().contains(&mid_req_id) {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for AI delta");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        commands::ai_cancel_generation(mid_req_id.clone()).expect("mid-stream cancel ok");
        let mid_err = task
            .await
            .expect("join mid task")
            .expect_err("mid-cancelled stream must return Cancelled");
        assert_eq!(mid_err.code, AppErrorCode::Cancelled);
        assert!(!shared_ai_session_registry().contains(&mid_req_id));
        assert_eq!(active_ai_generation_count(), 0);

        let disconnect = server
            .wait_for_disconnect(0, Duration::from_secs(2))
            .expect("SSE server must detect client disconnect");
        assert!(matches!(
            disconnect,
            DisconnectReason::ClientClosed | DisconnectReason::ClientReset
        ));

        assert!(guard.close_async().await);
    });
}

// ============================================================================
// a13: 布局持久化、多仓隔离、坏值拒绝、损坏 JSON 回退与仅写 app_data_dir
// ============================================================================
#[test]
fn a13_layout_persistence_multi_repo_isolation_validation_and_app_data_only() {
    let app_data_guard =
        ExclusiveTempDir::new("turret-a13-app-data").expect("create isolated app_data_dir");
    let app_data_dir = app_data_guard.path().to_path_buf();

    let repo_a = FixtureRepo::normal_repo(2026_1301);
    let repo_b = FixtureRepo::normal_repo(2026_1302);

    let layout_a = LayoutSnapshot {
        repo_id: Some("repo-a13-alpha".to_string()),
        window_kind: WindowKind::Main,
        display_id: Some("display-primary".to_string()),
        x: 64,
        y: 48,
        width: 1440,
        height: 900,
        sidebar_width: 288,
        right_panel_width: 504,
        sidebar_ratio: 0.20,
        middle_ratio: 0.45,
        right_ratio: 0.35,
        working_copy_composer_ratio: 0.34,
        ..LayoutSnapshot::default_main()
    };

    let layout_b = LayoutSnapshot {
        repo_id: Some("repo-a13-beta".to_string()),
        window_kind: WindowKind::Main,
        display_id: Some("display-secondary".to_string()),
        x: 120,
        y: 80,
        width: 1200,
        height: 760,
        sidebar_width: 216,
        right_panel_width: 480,
        sidebar_ratio: 0.18,
        middle_ratio: 0.42,
        right_ratio: 0.40,
        working_copy_composer_ratio: 0.22,
        ..LayoutSnapshot::default_main()
    };

    // 1. 直接 API、多仓隔离往返与 P0-03 单调写入序号防旧覆新验证
    let repo_a_before = capture_repo_tree_and_git_snapshot(repo_a.path());
    let repo_b_before = capture_repo_tree_and_git_snapshot(repo_b.path());
    repo_a
        .verify_isolated_local_config()
        .expect("repo_a fixture config must isolate signing/hooks/identity");

    let mut sequenced_a_v2 = layout_a.clone();
    sequenced_a_v2.write_sequence = Some(2);
    sequenced_a_v2.working_copy_composer_ratio = 0.58;
    layout_save_in_dir(&app_data_dir, sequenced_a_v2.clone()).expect("save layout A seq=2");
    layout_save_in_dir(&app_data_dir, layout_b.clone()).expect("save layout B");

    // 旧写入序号 seq=1 晚到必须被拒收（StaleState）且磁盘真值保持 0.58
    let mut stale_a_v1 = layout_a.clone();
    stale_a_v1.write_sequence = Some(1);
    stale_a_v1.working_copy_composer_ratio = 0.35;
    let stale_err = layout_save_in_dir(&app_data_dir, stale_a_v1)
        .expect_err("stale write_sequence <= existing must be rejected");
    assert_eq!(stale_err.code, AppErrorCode::StaleState);
    assert_eq!(
        stale_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some("stale_write_sequence")
    );

    // 无序号旧写入不得覆盖已启用写入序号的条目
    let no_seq_err = layout_save_in_dir(&app_data_dir, layout_a.clone())
        .expect_err("unsequenced save must not overwrite sequenced entry");
    assert_eq!(no_seq_err.code, AppErrorCode::StaleState);

    let loaded_a = layout_load_in_dir(
        &app_data_dir,
        Some("repo-a13-alpha".to_string()),
        WindowKind::Main,
    )
    .expect("load layout A");
    let loaded_b = layout_load_in_dir(
        &app_data_dir,
        Some("repo-a13-beta".to_string()),
        WindowKind::Main,
    )
    .expect("load layout B");
    assert_eq!(loaded_a, sequenced_a_v2);
    assert_eq!(loaded_a.write_sequence, Some(2));
    assert_eq!(loaded_b, layout_b);
    assert_ne!(loaded_a.sidebar_ratio, loaded_b.sidebar_ratio);
    assert_ne!(
        loaded_a.working_copy_composer_ratio,
        loaded_b.working_copy_composer_ratio
    );

    // P0-05：严格拒绝向 Git 仓库工作区、子目录或 .git 目录内写入/读取布局文件
    for forbidden_dir in [
        repo_a.path().to_path_buf(),
        repo_a.path().join(".git"),
        repo_a.path().join("src"),
    ] {
        assert_eq!(
            validate_layout_app_data_dir(&forbidden_dir)
                .expect_err("Git workspace/.git path must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            layout_save_in_dir(&forbidden_dir, layout_b.clone())
                .expect_err("layout_save_in_dir inside Git repo must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    // P0-06：原子替换成功且非 NotFound 读取错误必须保留原目标并报错
    let atomic_dir = ExclusiveTempDir::new("turret-a13-atomic").expect("atomic temp dir");
    let dst_file = atomic_dir.path().join("target.json");
    let src_file = atomic_dir.path().join("new.tmp");
    fs::write(&dst_file, b"old-content").expect("write old dst");
    fs::write(&src_file, b"new-content").expect("write new src");
    atomic_replace_file(&src_file, &dst_file).expect("atomic_replace_file must succeed");
    assert_eq!(
        fs::read(&dst_file).expect("read replaced dst"),
        b"new-content"
    );

    let io_err_dir = ExclusiveTempDir::new("turret-a13-io-err").expect("io err temp dir");
    fs::create_dir(io_err_dir.path().join("layout-store.json"))
        .expect("create dir at layout-store.json to trigger non-NotFound read error");
    assert_eq!(
        layout_load_in_dir(
            io_err_dir.path(),
            Some("repo-io".to_string()),
            WindowKind::Main
        )
        .expect_err("non-NotFound read error must fail instead of falling back to empty store")
        .code,
        AppErrorCode::IoError
    );
    assert_eq!(
        layout_save_in_dir(io_err_dir.path(), layout_b.clone())
            .expect_err(
                "non-NotFound read error during save must preserve original target and fail"
            )
            .code,
        AppErrorCode::IoError
    );
    assert!(io_err_dir.path().join("layout-store.json").is_dir());

    // 2. 通过 dispatch_ipc_smoke 走跨边界序列化往返
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let global_layout = LayoutSnapshot {
            repo_id: None,
            window_kind: WindowKind::Bookmarks,
            width: 1024,
            height: 700,
            ..LayoutSnapshot::default_main()
        };
        dispatch_ipc_smoke(
            "layout_save",
            json!({ "layout": global_layout }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("smoke layout_save");

        let loaded_val = dispatch_ipc_smoke(
            "layout_load",
            json!({ "repoId": null, "windowKind": "bookmarks" }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("smoke layout_load");
        let loaded_bookmarks: LayoutSnapshot =
            serde_json::from_value(loaded_val).expect("deserialize loaded bookmarks layout");
        assert_eq!(loaded_bookmarks.window_kind, WindowKind::Bookmarks);
        assert_eq!(loaded_bookmarks.width, 1024);
    });

    // 3. 坏值保存严格拒绝（NaN / 比例和 != 1 / 窗口过窄 / 列宽过窄 / 上下比例越界）
    let mut bad_nan = layout_a.clone();
    bad_nan.sidebar_ratio = f64::NAN;
    assert_eq!(
        validate_layout_snapshot_for_save(&bad_nan)
            .expect_err("NaN ratio rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut bad_sum = layout_a.clone();
    bad_sum.sidebar_ratio = 0.50;
    bad_sum.middle_ratio = 0.50;
    bad_sum.right_ratio = 0.50;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_sum)
            .expect_err("ratio sum != 1 rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut bad_width = layout_a.clone();
    bad_width.width = MIN_WINDOW_WIDTH - 1;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_width)
            .expect_err("width < MIN_WINDOW_WIDTH rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut bad_sidebar = layout_a.clone();
    bad_sidebar.sidebar_width = MIN_SIDEBAR_WIDTH - 1;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_sidebar)
            .expect_err("sidebar_width < MIN_SIDEBAR_WIDTH rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut bad_right = layout_a.clone();
    bad_right.right_panel_width = MIN_RIGHT_PANEL_WIDTH - 1;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_right)
            .expect_err("right_panel_width < MIN_RIGHT_PANEL_WIDTH rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut bad_composer_ratio = layout_a.clone();
    bad_composer_ratio.working_copy_composer_ratio = 0.95;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_composer_ratio)
            .expect_err("composer ratio out of [0.15, 0.75] rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    // 4. 损坏 JSON 文件与越界持久化记录读取安全回退
    let store_file = app_data_dir.join("layout-store.json");
    assert!(store_file.is_file());
    fs::write(&store_file, b"{corrupt json!!!").expect("corrupt layout-store.json");
    let recovered = layout_load_in_dir(
        &app_data_dir,
        Some("repo-a13-alpha".to_string()),
        WindowKind::Main,
    )
    .expect("corrupt JSON must safely fallback to default");
    assert_eq!(recovered.repo_id.as_deref(), Some("repo-a13-alpha"));
    assert_eq!(recovered.window_kind, WindowKind::Main);
    assert!(recovered.has_valid_column_ratios());
    assert!(recovered.width >= MIN_WINDOW_WIDTH);

    let mut dirty_loaded = LayoutSnapshot::default_main();
    dirty_loaded.repo_id = Some("repo-sanitized".to_string());
    dirty_loaded.sidebar_ratio = -2.0;
    dirty_loaded.working_copy_composer_ratio = 5.0;
    let sanitized = sanitize_loaded_layout(
        dirty_loaded,
        Some("repo-sanitized".to_string()),
        WindowKind::Main,
    );
    assert_eq!(sanitized.repo_id.as_deref(), Some("repo-sanitized"));
    assert!(sanitized.has_valid_column_ratios());
    assert!(
        (0.15..=0.75).contains(&sanitized.working_copy_composer_ratio),
        "sanitized composer ratio must be inside [0.15, 0.75]"
    );

    // 5. P1-09：对参与验证的真实 Git 仓库执行完整文件清单与 .git 字节级前后比对，确保零污染
    assert_repo_snapshot_unchanged(repo_a.path(), &repo_a_before, "a13 repo_a");
    assert_repo_snapshot_unchanged(repo_b.path(), &repo_b_before, "a13 repo_b");
}

// ============================================================================
// a14: 双端 43 项原生菜单规范、完整 IpcEventEnvelope 定向投递/错误传播、action_dispatch 与 media.release（P0-07 / P0-09）
// ============================================================================
#[test]
fn a14_action_dispatch_delivered_unimplemented_invalid_and_media_release() {
    // 1. 校验 macOS 与 Windows 双端原生菜单规范严格覆盖 actions-expected.json 全部 43 项动作（无重复、无遗漏、Space 不挂全局加速器）
    let actions_doc: Value =
        serde_json::from_str(ACTIONS_EXPECTED_CONTRACT_JSON).expect("parse actions-expected.json");
    let expected_ids: BTreeSet<String> = actions_doc["actions"]
        .as_array()
        .expect("actions array")
        .iter()
        .map(|entry| entry["id"].as_str().expect("action id").to_string())
        .collect();
    assert_eq!(expected_ids.len(), 43);

    for target in [PlatformTarget::MacOs, PlatformTarget::Windows] {
        let menu_spec = build_native_menu_spec(target);
        let collected = menu_spec.collect_action_ids();
        let unique: BTreeSet<String> = collected.iter().cloned().collect();
        assert_eq!(
            collected.len(),
            43,
            "native menu spec for {target:?} must contain 43 actions without duplicates"
        );
        assert_eq!(
            unique, expected_ids,
            "native menu spec for {target:?} must exactly match actions-expected.json"
        );
    }

    // 2. 校验完整 IpcEventEnvelope 定向活动窗口投递、主窗口回退、无窗口拒收与 emit 错误传播（P0-07 / P0-09）
    let windows_with_focus = vec![
        ActionTargetWindow {
            label: "main".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: "secondary".to_string(),
            focused: true,
        },
    ];
    let mut emitted_targets: Vec<(String, IpcEventEnvelope<ActionDispatchEventPayload>)> =
        Vec::new();
    let delivery = dispatch_action_envelope_to_targets(
        "view.ignore_whitespace",
        Some("repo-a14-win".to_string()),
        &windows_with_focus,
        |label, env| {
            emitted_targets.push((label.to_string(), env.clone()));
            Ok(())
        },
    )
    .expect("dispatch to focused window must succeed");
    assert_eq!(delivery.target_window_label.as_deref(), Some("secondary"));
    assert_eq!(delivery.delivered_labels, vec!["secondary".to_string()]);
    assert!(!delivery.used_broadcast_fallback);
    assert_eq!(delivery.envelope.event_name, ACTION_DISPATCH_EVENT);
    assert_eq!(
        delivery.envelope.payload.action_id,
        "view.ignore_whitespace"
    );
    assert_eq!(
        delivery.envelope.payload.repo_id.as_deref(),
        Some("repo-a14-win")
    );
    assert!(!delivery.envelope.payload.invocation_id.is_empty());
    assert_eq!(emitted_targets.len(), 1);
    assert_eq!(emitted_targets[0].0, "secondary");

    // 无活动窗口必须返回错误（不再静默成功）
    let no_win_err = dispatch_action_envelope_to_targets(
        "view.toggle_sidebar",
        None,
        &[],
        |_label, _env| Ok(()),
    )
    .expect_err("dispatch without any target window must fail");
    assert_eq!(no_win_err.code, AppErrorCode::Internal);

    // 窗口 emit 错误必须如实传播（不再静默吞错）
    let emit_err = dispatch_action_envelope_to_targets(
        "view.toggle_sidebar",
        None,
        &windows_with_focus,
        |_label, _env| Err("simulated webview emit failure".to_string()),
    )
    .expect_err("emit failure must propagate as error");
    assert_eq!(emit_err.code, AppErrorCode::Internal);
    assert!(emit_err.message.contains("simulated webview emit failure"));

    let repo = FixtureRepo::media_and_metadata(2026_1401);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open repo for action_dispatch");
        let guard = SharedRepoGuard::new(snap.repo_id.clone());

        // 注册进程内只读观察监听器（用 RAII 守卫确保退出即解绑），验证 action_dispatch 发出完整信封
        let observed_envelopes =
            Arc::new(Mutex::new(Vec::<IpcEventEnvelope<ActionDispatchEventPayload>>::new()));
        let observed_cb = Arc::clone(&observed_envelopes);
        let filter_repo_id = snap.repo_id.clone();
        let _listener_guard = ActionListenerGuard {
            id: register_action_dispatch_listener(move |env| {
                if env.payload.repo_id.as_deref() == Some(filter_repo_id.as_str())
                    || env.payload.action_id == "view.toggle_sidebar"
                {
                    observed_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(env.clone());
                }
                Ok(())
            }),
        };

        // 3. 已交付全局与仓库动作成功路由（含 10F.1 view.toggle_sidebar）
        for global_action in [
            "view.working_copy",
            "view.toggle_sidebar",
            "app.about",
            "app.settings",
            "help.documentation",
        ] {
            commands::action_dispatch(global_action.to_string(), None)
                .await
                .unwrap_or_else(|err| panic!("delivered action {global_action} failed: {err}"));
        }
        commands::action_dispatch("repo.refresh".to_string(), Some(snap.repo_id.clone()))
            .await
            .expect("repo.refresh with open repoId must succeed");
        commands::action_dispatch("view.diff_unified".to_string(), Some(snap.repo_id.clone()))
            .await
            .expect("view.diff_unified with open repoId must succeed");
        commands::action_dispatch(
            "view.ignore_whitespace".to_string(),
            Some(snap.repo_id.clone()),
        )
        .await
        .expect("view.ignore_whitespace with open repoId must succeed");

        {
            let captured = observed_envelopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(
                captured
                    .iter()
                    .any(|e| e.event_name == ACTION_DISPATCH_EVENT
                        && e.payload.action_id == "view.toggle_sidebar"),
                "view.toggle_sidebar must emit full IpcEventEnvelope"
            );
            assert!(
                captured
                    .iter()
                    .any(|e| e.event_name == ACTION_DISPATCH_EVENT
                        && e.payload.action_id == "view.ignore_whitespace"
                        && e.payload.repo_id.as_deref() == Some(snap.repo_id.as_str())
                        && e.state_version == Some(snap.state_version)),
                "view.ignore_whitespace must emit full IpcEventEnvelope bound to repo and state_version"
            );
        }

        // 4. 未交付动作返回 NotImplemented
        for future_action in [
            "view.history",
            "branch.new",
            "remote.fetch",
            "unknown.action",
        ] {
            let err = commands::action_dispatch(future_action.to_string(), None)
                .await
                .expect_err(&format!("{future_action} must return NotImplemented"));
            assert_eq!(err.code, AppErrorCode::NotImplemented);
        }

        // 5. 空/非法参数返回 InvalidInput
        assert_eq!(
            commands::action_dispatch("   ".to_string(), None)
                .await
                .expect_err("blank actionId must return InvalidInput")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            commands::action_dispatch("repo.refresh".to_string(), None)
                .await
                .expect_err("repo.refresh without repoId must return InvalidInput")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            commands::action_dispatch("media.release:   ".to_string(), None)
                .await
                .expect_err("blank media.release handle must return InvalidInput")
                .code,
            AppErrorCode::InvalidInput
        );

        // 6. media.release:<handle> 真实释放图片预览句柄
        let img_diff = commands::repo_get_diff(make_diff_req(
            &snap.repo_id,
            "assets/sample.png",
            DiffBasis::Staged,
            false,
            snap.state_version,
            snap.index_version,
            "req-a14-img",
        ))
        .await
        .expect("get staged image diff");
        let handle_str = img_diff
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .and_then(|s| s.preview_handle.clone())
            .expect("image preview handle");

        assert!(resolve_image_preview_handle(
            &handle_str,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .is_ok());

        commands::action_dispatch(
            format!("media.release:{handle_str}"),
            Some(snap.repo_id.clone()),
        )
        .await
        .expect("media.release:<handle> must succeed");

        let after_release = resolve_image_preview_handle(
            &handle_str,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect_err("released handle must return StaleState");
        assert_eq!(after_release.code, AppErrorCode::StaleState);

        assert!(guard.close_async().await);
    });
}

// ============================================================================
// a15: 六类图片三版本双基准四侧真实字节/尺寸/turret-preview 协议校验、SVG 安全拦截与句柄失效（P0-01 / P0-10）
// ============================================================================
#[test]
fn a15_six_image_formats_dual_basis_svg_security_and_handle_invalidation() {
    let repo = FixtureRepo::media_and_metadata(2026_1501);
    // 将 Working Tree 的 ICO 升级为含 48x48 的独立尺寸样本，确保 6 种格式在 HEAD / Index / Worktree 三版本尺寸与字节均严格不同
    repo.try_write_repo_file(
        "assets/sample.ico",
        &make_valid_ico(&[
            (16, 16, [0x25, 0x63, 0xeb, 0xff]),
            (24, 24, [0x7c, 0x3a, 0xed, 0xff]),
            (48, 48, [0xea, 0x58, 0x0c, 0xff]),
        ]),
    )
    .expect("write distinct worktree 48x48 ico");

    let unsafe_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><script>alert(1)</script><rect width="20" height="20"/></svg>"##;
    repo.try_write_repo_file("assets/malicious.svg", unsafe_svg.as_bytes())
        .expect("write malicious.svg");

    // 10F P0-10：显式写入仅含 8 字节 PNG 签名 + 25 字节 IHDR（缺失 IDAT/IEND）的 33 字节截断 PNG 样本
    let full_png_for_trunc = make_minimal_png(4, 3, [0x25, 0x63, 0xeb, 0xff]);
    let truncated_png_33 = &full_png_for_trunc[..33];
    assert_eq!(truncated_png_33.len(), 33);
    repo.try_write_repo_file("assets/truncated_33.png", truncated_png_33)
        .expect("write 33-byte truncated PNG");

    // 10I R2 P0-13：显式写入仅含合法 IHDR + IEND、缺失 IDAT 的 45 字节空壳 PNG 样本（必须被完整结构校验拒收）
    let mut empty_shell_no_idat = Vec::with_capacity(45);
    empty_shell_no_idat.extend_from_slice(&full_png_for_trunc[..33]);
    empty_shell_no_idat.extend_from_slice(&full_png_for_trunc[full_png_for_trunc.len() - 12..]);
    assert_eq!(empty_shell_no_idat.len(), 45);
    repo.try_write_repo_file("assets/empty_shell_no_idat.png", &empty_shell_no_idat)
        .expect("write 45-byte empty-shell PNG missing IDAT");

    // 10I R2 P0-13：同时构造仅含 IHDR + 0 字节空 IDAT 块 + IEND 的 57 字节空壳 PNG 样本（必须同样拒收）
    let mut empty_idat_zero = Vec::with_capacity(57);
    empty_idat_zero.extend_from_slice(&full_png_for_trunc[..33]);
    // 0 字节 IDAT chunk：len=0, type="IDAT", IEEE CRC32("IDAT") = 0x35AF061E
    empty_idat_zero
        .extend_from_slice(&[0, 0, 0, 0, b'I', b'D', b'A', b'T', 0x35, 0xAF, 0x06, 0x1E]);
    empty_idat_zero.extend_from_slice(&full_png_for_trunc[full_png_for_trunc.len() - 12..]);
    assert_eq!(empty_idat_zero.len(), 57);
    repo.try_write_repo_file("assets/empty_idat_zero.png", &empty_idat_zero)
        .expect("write 57-byte zero-length IDAT PNG");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open a15 repo");

        let specs = [
            (
                "assets/sample.png",
                "png",
                "image/png",
                (2, 2),
                (4, 3),
                (6, 5),
            ),
            (
                "assets/sample.jpg",
                "jpeg",
                "image/jpeg",
                (6, 5),
                (12, 10),
                (20, 18),
            ),
            (
                "assets/sample.svg",
                "svg",
                "image/svg+xml",
                (16, 16),
                (24, 20),
                (32, 28),
            ),
            (
                "assets/sample.webp",
                "webp",
                "image/webp",
                (4, 4),
                (8, 6),
                (16, 12),
            ),
            (
                "assets/sample.gif",
                "gif",
                "image/gif",
                (2, 2),
                (5, 4),
                (9, 7),
            ),
            (
                "assets/sample.ico",
                "ico",
                "image/x-icon",
                (16, 16),
                (32, 32),
                (48, 48),
            ),
        ];

        let mut handle_to_invalidate = String::new();
        let mut fp_to_invalidate = String::new();
        for (path, fmt, mime, head_dims, idx_dims, wt_dims) in specs {
            let head_bytes = read_git_blob(&repo, &format!("HEAD:{path}"));
            let index_bytes = read_git_blob(&repo, &format!(":{path}"));
            let wt_bytes = fs::read(repo.path().join(path)).expect("read worktree image");
            assert_ne!(
                head_bytes, index_bytes,
                "HEAD vs Index must differ for {path}"
            );
            assert_ne!(
                index_bytes, wt_bytes,
                "Index vs Worktree must differ for {path}"
            );
            assert_ne!(
                head_bytes, wt_bytes,
                "HEAD vs Worktree must differ for {path}"
            );

            // Staged = HEAD vs Index（双侧真实字节 + 尺寸 + turret-preview 协议全量校验）
            let staged = read_file_diff(
                &handle,
                make_diff_req(
                    &snap.repo_id,
                    path,
                    DiffBasis::Staged,
                    false,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-a15-staged-{fmt}"),
                ),
            )
            .await
            .expect("staged image diff");
            verify_image_diff_matches_expected_sides(
                &staged,
                DiffBasis::Staged,
                mime,
                &snap.repo_id,
                snap.state_version,
                snap.index_version,
                &head_bytes,
                &index_bytes,
                head_dims,
                idx_dims,
            )
            .unwrap_or_else(|msg| panic!("staged verification failed for {path}: {msg}"));

            // Unstaged = Index vs Working Tree（双侧真实字节 + 尺寸 + turret-preview 协议全量校验）
            let unstaged = read_file_diff(
                &handle,
                make_diff_req(
                    &snap.repo_id,
                    path,
                    DiffBasis::Unstaged,
                    false,
                    snap.state_version,
                    snap.index_version,
                    &format!("req-a15-unstaged-{fmt}"),
                ),
            )
            .await
            .expect("unstaged image diff");
            verify_image_diff_matches_expected_sides(
                &unstaged,
                DiffBasis::Unstaged,
                mime,
                &snap.repo_id,
                snap.state_version,
                snap.index_version,
                &index_bytes,
                &wt_bytes,
                idx_dims,
                wt_dims,
            )
            .unwrap_or_else(|msg| panic!("unstaged verification failed for {path}: {msg}"));

            let s_new = staged
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("staged new_side");
            let u_old = unstaged
                .image_diff
                .as_ref()
                .and_then(|m| m.old_side.as_ref())
                .expect("unstaged old_side");
            let u_new = unstaged
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("unstaged new_side");
            assert_eq!(u_old.fingerprint, s_new.fingerprint);
            handle_to_invalidate = u_new
                .preview_handle
                .clone()
                .expect("unstaged preview handle");
            fp_to_invalidate = u_new.fingerprint.clone();
        }

        // turret-preview 协议负例安全检查（外部 Origin -> 403，错侧/错基准 -> 403，POST/缺参 -> 400）
        let valid_uri = build_turret_preview_test_uri(
            &handle_to_invalidate,
            &snap.repo_id,
            DiffBasis::Unstaged,
            snap.state_version,
            snap.index_version,
            "new",
            &fp_to_invalidate,
        );
        assert_eq!(
            resolve_turret_preview_uri("GET", &valid_uri, Some("https://evil.example")).status,
            403
        );
        assert_eq!(
            resolve_turret_preview_uri("POST", &valid_uri, Some("tauri://localhost")).status,
            400
        );
        let wrong_side_uri = build_turret_preview_test_uri(
            &handle_to_invalidate,
            &snap.repo_id,
            DiffBasis::Unstaged,
            snap.state_version,
            snap.index_version,
            "old",
            &fp_to_invalidate,
        );
        assert_eq!(
            resolve_turret_preview_uri("GET", &wrong_side_uri, Some("tauri://localhost")).status,
            403
        );

        // SVG 安全拦截验证
        let bad_svg_diff = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "assets/malicious.svg",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a15-bad-svg",
            ),
        )
        .await
        .expect("malicious svg returns safe diagnostic diff");
        assert_eq!(bad_svg_diff.kind, DiffKind::Image);
        assert!(bad_svg_diff
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .and_then(|s| s.preview_handle.as_ref())
            .is_none());
        assert!(bad_svg_diff
            .content_text
            .as_deref()
            .unwrap_or("")
            .contains("security policy"));

        // 10F P0-10：33 字节截断 PNG（仅签名 + IHDR，无 IDAT/IEND）必须被完整结构校验拒绝，绝不签发预览句柄
        let truncated_png_diff = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "assets/truncated_33.png",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a15-truncated-png-33",
            ),
        )
        .await
        .expect("truncated 33-byte png returns controlled corrupted diagnostic diff");
        assert_eq!(truncated_png_diff.kind, DiffKind::Image);
        let trunc_side = truncated_png_diff
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .expect("truncated png new_side metadata");
        assert!(
            trunc_side.preview_handle.is_none(),
            "33-byte truncated PNG must never be issued a preview handle"
        );
        assert_eq!(trunc_side.width, 0);
        assert_eq!(trunc_side.height, 0);
        assert_eq!(trunc_side.byte_size, 33);
        assert!(
            truncated_png_diff
                .content_text
                .as_deref()
                .unwrap_or("")
                .contains("Corrupted 'png'"),
            "truncated 33-byte PNG must report corrupted PNG diagnostic, got: {:?}",
            truncated_png_diff.content_text
        );

        // 10I R2 P0-13：缺失 IDAT（仅 IHDR+IEND）与 0 字节空 IDAT 的空壳 PNG 均必须被完整结构校验拒收且不签发预览句柄
        for (shell_path, expected_len, req_id) in [
            ("assets/empty_shell_no_idat.png", 45u64, "req-a15-no-idat-png"),
            ("assets/empty_idat_zero.png", 57u64, "req-a15-zero-idat-png"),
        ] {
            let shell_diff = read_file_diff(
                &handle,
                make_diff_req(
                    &snap.repo_id,
                    shell_path,
                    DiffBasis::Unstaged,
                    false,
                    snap.state_version,
                    snap.index_version,
                    req_id,
                ),
            )
            .await
            .expect("empty-shell PNG without valid IDAT returns controlled corrupted diagnostic");
            assert_eq!(shell_diff.kind, DiffKind::Image, "case {shell_path}");
            let shell_side = shell_diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("empty-shell png new_side metadata");
            assert!(
                shell_side.preview_handle.is_none(),
                "empty-shell PNG '{shell_path}' without non-empty IDAT must never receive preview handle"
            );
            assert_eq!(shell_side.width, 0, "case {shell_path}");
            assert_eq!(shell_side.height, 0, "case {shell_path}");
            assert_eq!(shell_side.byte_size, expected_len, "case {shell_path}");
            assert!(
                shell_diff
                    .content_text
                    .as_deref()
                    .unwrap_or("")
                    .contains("Corrupted 'png'"),
                "empty-shell PNG '{shell_path}' must report corrupted PNG diagnostic, got: {:?}",
                shell_diff.content_text
            );
        }

        // 升版失效 + turret-preview 返回 404 + 显式释放验证
        let invalidated_count = invalidate_image_previews_for_version(
            &snap.repo_id,
            snap.state_version + 1,
            snap.index_version,
        );
        assert!(invalidated_count > 0);
        let stale_err = resolve_image_preview_handle(
            &handle_to_invalidate,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect_err("invalidated handle must fail with StaleState");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        assert_eq!(
            resolve_turret_preview_uri("GET", &valid_uri, Some("tauri://localhost")).status,
            404
        );

        let _ = release_image_preview_handle(&handle_to_invalidate);
        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

// ============================================================================
// a16: 纯 Mode (100644<->100755)、纯 Rename、混合改动与无伪文本 Patch
// ============================================================================
#[test]
fn a16_metadata_mode_only_pure_rename_mixed_changes_and_no_fake_patch() {
    let repo = FixtureRepo::media_and_metadata(2026_1601);

    // 另建一个含 100755 -> 100644 反向权限变更与图片改权限的仓库
    let rev_repo = FixtureRepo::normal_repo(2026_1602);
    rev_repo
        .try_write_repo_file("scripts/tool.sh", b"#!/bin/sh\necho ok\n")
        .expect("write tool.sh");
    set_executable_permissions(&rev_repo.path().join("scripts/tool.sh")).expect("chmod +x tool.sh");
    run_git_ok(&rev_repo, &["add", "scripts/tool.sh"]);
    run_git_ok(
        &rev_repo,
        &["update-index", "--chmod=+x", "scripts/tool.sh"],
    );
    run_git_ok(&rev_repo, &["commit", "-m", "chore: executable script"]);
    run_git_ok(
        &rev_repo,
        &["update-index", "--chmod=-x", "scripts/tool.sh"],
    );

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open a16 repo");

        // 1. 100644 -> 100755 纯 Mode（文本脚本与独立图片均无伪 Patch）
        let script_mode = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "scripts/run.sh",
                DiffBasis::Staged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a16-mode-up",
            ),
        )
        .await
        .expect("script mode diff");
        assert_eq!(script_mode.kind, DiffKind::ModeOnly);
        assert_eq!(script_mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(script_mode.new_mode.as_deref(), Some("100755"));
        assert!(script_mode.lines.is_empty());
        assert_eq!(script_mode.hunk_count, 0);

        let img_mode = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "assets/mode_only.gif",
                DiffBasis::Staged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a16-img-mode",
            ),
        )
        .await
        .expect("image mode-only diff");
        assert_eq!(img_mode.kind, DiffKind::ModeOnly);
        assert_eq!(img_mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(img_mode.new_mode.as_deref(), Some("100755"));
        assert!(img_mode.lines.is_empty());
        assert!(img_mode.image_diff.is_none());

        // 2. 100755 -> 100644 反向纯 Mode
        let (rev_handle, rev_snap) = manager
            .open_repo_handle(rev_repo.path(), None)
            .await
            .expect("open rev mode repo");
        let mode_down = read_file_diff(
            &rev_handle,
            make_diff_req(
                &rev_snap.repo_id,
                "scripts/tool.sh",
                DiffBasis::Staged,
                false,
                rev_snap.state_version,
                rev_snap.index_version,
                "req-a16-mode-down",
            ),
        )
        .await
        .expect("100755 -> 100644 diff");
        assert_eq!(mode_down.kind, DiffKind::ModeOnly);
        assert_eq!(mode_down.old_mode.as_deref(), Some("100755"));
        assert_eq!(mode_down.new_mode.as_deref(), Some("100644"));
        assert!(mode_down.lines.is_empty());

        // 3. 纯 Rename（100% 相似）无伪文本 Patch
        let pure_rename = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "docs/renamed.md",
                DiffBasis::Staged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a16-rename",
            ),
        )
        .await
        .expect("pure rename diff");
        assert_eq!(pure_rename.kind, DiffKind::RenameOnly);
        assert_eq!(pure_rename.old_path.as_deref(), Some("docs/original.md"));
        assert_eq!(pure_rename.new_path.as_deref(), Some("docs/renamed.md"));
        assert!(pure_rename.lines.is_empty());
        assert_eq!(pure_rename.hunk_count, 0);

        // 4. 混合改动（重命名 + 改内容）返回 Text 且保留 old_path / new_path
        let mixed_rename = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "docs/modify_rename_new.md",
                DiffBasis::Staged,
                false,
                snap.state_version,
                snap.index_version,
                "req-a16-mixed",
            ),
        )
        .await
        .expect("mixed rename+content diff");
        assert_eq!(mixed_rename.kind, DiffKind::Text);
        assert_eq!(
            mixed_rename.old_path.as_deref(),
            Some("docs/modify_rename_old.md")
        );
        assert_eq!(
            mixed_rename.new_path.as_deref(),
            Some("docs/modify_rename_new.md")
        );
        assert!(mixed_rename.hunk_count >= 1);
        assert!(!mixed_rename.lines.is_empty());

        // 5. P1-07 真实 Git 仓库验证「同 blob 同时改名与 chmod」复合纯元数据（文本+二进制+双基准+暂存往返）
        let compound_repo = FixtureRepo::normal_repo(2026_1603);
        let compound_script_bytes = b"#!/bin/sh\necho compound-pure-metadata-check\n";
        let compound_bin_bytes = [0x00_u8, 0x01, 0x02, 0x7f, 0x80, 0xff, 0x42, 0x99];
        compound_repo
            .try_write_repo_file("scripts/compound_old.sh", compound_script_bytes)
            .expect("write compound_old.sh");
        compound_repo
            .try_write_repo_file("assets/compound_old.bin", &compound_bin_bytes)
            .expect("write compound_old.bin");
        run_git_ok(
            &compound_repo,
            &["add", "scripts/compound_old.sh", "assets/compound_old.bin"],
        );
        run_git_ok(
            &compound_repo,
            &["commit", "-m", "chore: seed compound blobs"],
        );

        run_git_ok(
            &compound_repo,
            &["mv", "scripts/compound_old.sh", "scripts/compound_new.sh"],
        );
        set_executable_permissions(&compound_repo.path().join("scripts/compound_new.sh"))
            .expect("chmod +x compound_new.sh");
        run_git_ok(
            &compound_repo,
            &["update-index", "--chmod=+x", "scripts/compound_new.sh"],
        );

        run_git_ok(
            &compound_repo,
            &["mv", "assets/compound_old.bin", "assets/compound_new.bin"],
        );
        set_executable_permissions(&compound_repo.path().join("assets/compound_new.bin"))
            .expect("chmod +x compound_new.bin");
        run_git_ok(
            &compound_repo,
            &["update-index", "--chmod=+x", "assets/compound_new.bin"],
        );

        let (comp_handle, comp_snap) = manager
            .open_repo_handle(compound_repo.path(), None)
            .await
            .expect("open compound repo");

        // Staged：文本同 blob 改名 + chmod
        let comp_text_staged = read_file_diff(
            &comp_handle,
            make_diff_req(
                &comp_snap.repo_id,
                "scripts/compound_new.sh",
                DiffBasis::Staged,
                false,
                comp_snap.state_version,
                comp_snap.index_version,
                "req-a16-compound-text-staged",
            ),
        )
        .await
        .expect("compound text staged diff");
        assert_eq!(comp_text_staged.kind, DiffKind::RenameOnly);
        assert_eq!(
            comp_text_staged.old_path.as_deref(),
            Some("scripts/compound_old.sh")
        );
        assert_eq!(
            comp_text_staged.new_path.as_deref(),
            Some("scripts/compound_new.sh")
        );
        assert_eq!(comp_text_staged.old_mode.as_deref(), Some("100644"));
        assert_eq!(comp_text_staged.new_mode.as_deref(), Some("100755"));
        assert!(comp_text_staged.lines.is_empty());
        assert_eq!(comp_text_staged.hunk_count, 0);
        assert!(comp_text_staged.content_text.is_none());
        assert!(comp_text_staged.image_diff.is_none());

        // Staged：二进制同 blob 改名 + chmod 也不得误入 Binary 分支
        let comp_bin_staged = read_file_diff(
            &comp_handle,
            make_diff_req(
                &comp_snap.repo_id,
                "assets/compound_new.bin",
                DiffBasis::Staged,
                false,
                comp_snap.state_version,
                comp_snap.index_version,
                "req-a16-compound-bin-staged",
            ),
        )
        .await
        .expect("compound binary staged diff");
        assert_eq!(comp_bin_staged.kind, DiffKind::RenameOnly);
        assert_eq!(
            comp_bin_staged.old_path.as_deref(),
            Some("assets/compound_old.bin")
        );
        assert_eq!(
            comp_bin_staged.new_path.as_deref(),
            Some("assets/compound_new.bin")
        );
        assert_eq!(comp_bin_staged.old_mode.as_deref(), Some("100644"));
        assert_eq!(comp_bin_staged.new_mode.as_deref(), Some("100755"));
        assert!(comp_bin_staged.lines.is_empty());
        assert_eq!(comp_bin_staged.hunk_count, 0);

        // Unstaged 对照（Index 与工作区一致时无伪改动）+ 文件级撤暂存/再暂存往返验证
        let comp_unstaged_clean = read_file_diff(
            &comp_handle,
            make_diff_req(
                &comp_snap.repo_id,
                "scripts/compound_new.sh",
                DiffBasis::Unstaged,
                false,
                comp_snap.state_version,
                comp_snap.index_version,
                "req-a16-compound-unstaged-clean",
            ),
        )
        .await
        .expect("compound unstaged clean diff");
        assert!(comp_unstaged_clean.lines.is_empty());
        assert_eq!(comp_unstaged_clean.hunk_count, 0);

        let after_unstage = unstage_paths(
            &comp_handle,
            UnstagePathsRequest {
                repo_id: comp_snap.repo_id.clone(),
                paths: vec![
                    "scripts/compound_old.sh".to_string(),
                    "scripts/compound_new.sh".to_string(),
                ],
                operation_id: "op-a16-unstage-compound".to_string(),
                expected_state_version: comp_snap.state_version,
                expected_index_version: comp_snap.index_version,
            },
            None,
        )
        .await
        .expect("unstage compound rename+chmod paths");
        assert_eq!(
            fs::read(compound_repo.path().join("scripts/compound_new.sh"))
                .expect("worktree file preserved after unstage"),
            compound_script_bytes
        );

        let after_restage = stage_paths(
            &comp_handle,
            StagePathsRequest {
                repo_id: after_unstage.repo_id.clone(),
                paths: vec![
                    "scripts/compound_old.sh".to_string(),
                    "scripts/compound_new.sh".to_string(),
                ],
                operation_id: "op-a16-restage-compound".to_string(),
                expected_state_version: after_unstage.state_version,
                expected_index_version: after_unstage.index_version,
            },
            None,
        )
        .await
        .expect("restage compound rename+chmod paths");
        if current_platform() == PlatformTarget::Windows {
            run_git_ok(
                &compound_repo,
                &["update-index", "--chmod=+x", "scripts/compound_new.sh"],
            );
        }
        let refreshed_comp = comp_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh after restage");
        assert!(refreshed_comp.state_version >= after_restage.state_version);

        let comp_after_roundtrip = read_file_diff(
            &comp_handle,
            make_diff_req(
                &refreshed_comp.repo_id,
                "scripts/compound_new.sh",
                DiffBasis::Staged,
                false,
                refreshed_comp.state_version,
                refreshed_comp.index_version,
                "req-a16-compound-roundtrip",
            ),
        )
        .await
        .expect("compound staged diff after roundtrip");
        assert_eq!(comp_after_roundtrip.kind, DiffKind::RenameOnly);
        assert_eq!(
            comp_after_roundtrip.old_path.as_deref(),
            Some("scripts/compound_old.sh")
        );
        assert_eq!(
            comp_after_roundtrip.new_path.as_deref(),
            Some("scripts/compound_new.sh")
        );
        assert_eq!(comp_after_roundtrip.old_mode.as_deref(), Some("100644"));
        assert_eq!(comp_after_roundtrip.new_mode.as_deref(), Some("100755"));
        assert!(comp_after_roundtrip.lines.is_empty());

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

// ============================================================================
// 故障注入反向证明 1（P0-10）：保持 DTO 元数据 100% 一致、仅交换句柄或底层字节，验收断言必定捕获错图
// ============================================================================
#[test]
fn fault_injection_wrong_image_basis_must_be_caught() {
    let repo = FixtureRepo::media_and_metadata(2026_1701);
    let head_bytes = read_git_blob(&repo, "HEAD:assets/sample.png");
    let index_bytes = read_git_blob(&repo, ":assets/sample.png");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo for image basis fault injection");

        let true_staged = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "assets/sample.png",
                DiffBasis::Staged,
                false,
                snap.state_version,
                snap.index_version,
                "req-fi-staged",
            ),
        )
        .await
        .expect("read true staged png");

        let true_unstaged = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "assets/sample.png",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-fi-unstaged",
            ),
        )
        .await
        .expect("read true unstaged png");

        // 对照组：真实 Staged 响应必须通过全量基准与真实字节校验
        assert!(
            verify_image_diff_matches_expected_sides(
                &true_staged,
                DiffBasis::Staged,
                "image/png",
                &snap.repo_id,
                snap.state_version,
                snap.index_version,
                &head_bytes,
                &index_bytes,
                (2, 2),
                (4, 3),
            )
            .is_ok(),
            "healthy Staged image diff must pass verification"
        );

        // 故障注入 A（P0-10 核心）：保持 DTO 元数据（width/height/byte_size/fingerprint）100% 不变，
        // 仅偷偷把 new_side.preview_handle 替换为 Worktree（Unstaged new_side）的句柄！
        let wt_handle = true_unstaged
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .and_then(|s| s.preview_handle.clone())
            .expect("worktree preview handle");
        let mut metadata_intact_swapped_handle = true_staged.clone();
        metadata_intact_swapped_handle
            .image_diff
            .as_mut()
            .expect("image_diff")
            .new_side
            .as_mut()
            .expect("new_side")
            .preview_handle = Some(wt_handle.clone());

        let caught_handle_swap = verify_image_diff_matches_expected_sides(
            &metadata_intact_swapped_handle,
            DiffBasis::Staged,
            "image/png",
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
            &head_bytes,
            &index_bytes,
            (2, 2),
            (4, 3),
        )
        .expect_err("metadata-preserving swapped handle MUST be caught");
        assert!(
            caught_handle_swap.contains("failed strict resolving")
                || caught_handle_swap.contains("do not match"),
            "unexpected handle swap error: {caught_handle_swap}"
        );
        // 同时核实底层实际字节确实不同（即使绕过 strict 解析，字节比对亦必捕获）
        let raw_wt_resolved = resolve_image_preview_handle(
            &wt_handle,
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
        )
        .expect("resolve raw wt handle");
        assert_ne!(raw_wt_resolved.bytes, index_bytes);

        // 故障注入 B：保持 DTO 元数据 100% 不变，仅把 Staged 自身的 old/new 句柄互换
        let old_h = true_staged
            .image_diff
            .as_ref()
            .and_then(|m| m.old_side.as_ref())
            .and_then(|s| s.preview_handle.clone())
            .expect("old handle");
        let new_h = true_staged
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .and_then(|s| s.preview_handle.clone())
            .expect("new handle");
        let mut old_new_swapped = true_staged.clone();
        old_new_swapped
            .image_diff
            .as_mut()
            .expect("image_diff")
            .old_side
            .as_mut()
            .expect("old_side")
            .preview_handle = Some(new_h);
        old_new_swapped
            .image_diff
            .as_mut()
            .expect("image_diff")
            .new_side
            .as_mut()
            .expect("new_side")
            .preview_handle = Some(old_h);
        assert!(verify_image_diff_matches_expected_sides(
            &old_new_swapped,
            DiffBasis::Staged,
            "image/png",
            &snap.repo_id,
            snap.state_version,
            snap.index_version,
            &head_bytes,
            &index_bytes,
            (2, 2),
            (4, 3),
        )
        .is_err());

        // 同时验证 panic 断言路径可被 catch_unwind 捕获
        let panic_caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            verify_image_diff_matches_expected_sides(
                &metadata_intact_swapped_handle,
                DiffBasis::Staged,
                "image/png",
                &snap.repo_id,
                snap.state_version,
                snap.index_version,
                &head_bytes,
                &index_bytes,
                (2, 2),
                (4, 3),
            )
            .expect("forged handle swap must panic here");
        }));
        assert!(panic_caught.is_err());

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });
}

// ============================================================================
// 故障注入反向证明 2（P1-02）：向真实序列化布局存储注入跨仓归属错配条目，验证真实加载路径拒绝采用并仅回退当前条目
// ============================================================================
#[test]
fn fault_injection_layout_cross_repo_leak_and_bad_values_must_be_caught() {
    let app_data = ExclusiveTempDir::new("turret-fi-layout").expect("create temp app_data");

    let layout_a = LayoutSnapshot {
        repo_id: Some("repo-fi-a".to_string()),
        sidebar_ratio: 0.22,
        middle_ratio: 0.43,
        right_ratio: 0.35,
        working_copy_composer_ratio: 0.46,
        ..LayoutSnapshot::default_main()
    };
    let layout_b = LayoutSnapshot {
        repo_id: Some("repo-fi-b".to_string()),
        sidebar_ratio: 0.16,
        middle_ratio: 0.44,
        right_ratio: 0.40,
        working_copy_composer_ratio: 0.22,
        ..LayoutSnapshot::default_main()
    };

    layout_save_in_dir(app_data.path(), layout_a.clone()).expect("save layout A");
    layout_save_in_dir(app_data.path(), layout_b.clone()).expect("save layout B");

    let loaded_b = layout_load_in_dir(
        app_data.path(),
        Some("repo-fi-b".to_string()),
        WindowKind::Main,
    )
    .expect("load layout B");
    assert!(
        verify_layout_isolation_and_bounds("repo-fi-b", 0.16, &loaded_b).is_ok(),
        "healthy isolated layout B must pass"
    );

    // P1-02 真实序列化存储故障注入：直接篡改 layout-store.json 中 repo-fi-b 键对应的快照为 repo-fi-a 归属对象
    let store_path = app_data.path().join("layout-store.json");
    let mut store_doc: Value =
        serde_json::from_slice(&fs::read(&store_path).expect("read serialized layout-store.json"))
            .expect("parse serialized layout-store.json");
    let layout_a_json = serde_json::to_value(&layout_a).expect("serialize layout A");
    store_doc["entries"]["main::repo:repo-fi-b"] = layout_a_json;
    fs::write(
        &store_path,
        serde_json::to_vec_pretty(&store_doc).expect("encode tampered store"),
    )
    .expect("write tampered layout-store.json");

    // 验证归属校验函数明确返回 layout_ownership_mismatch
    let own_err = validate_layout_ownership(&layout_a, Some("repo-fi-b"), WindowKind::Main)
        .expect_err("ownership mismatch must return InvalidInput");
    assert_eq!(own_err.code, AppErrorCode::InvalidInput);

    // 真实加载路径：repo-fi-b 必须拒绝采用 repo-fi-a 的 0.22/0.46 布局并仅回退当前条目为默认布局，绝不静默改写归属
    let loaded_b_tampered = layout_load_in_dir(
        app_data.path(),
        Some("repo-fi-b".to_string()),
        WindowKind::Main,
    )
    .expect("load tampered repo-fi-b should safely fallback to default");
    let default_main = LayoutSnapshot::default_main();
    assert_eq!(loaded_b_tampered.repo_id.as_deref(), Some("repo-fi-b"));
    assert!(
        (loaded_b_tampered.sidebar_ratio - default_main.sidebar_ratio).abs() < 1e-6,
        "tampered repo-fi-b must fallback to default sidebar_ratio, not adopt repo-fi-a's 0.22"
    );
    assert!(
        (loaded_b_tampered.working_copy_composer_ratio - default_main.working_copy_composer_ratio)
            .abs()
            < 1e-6
    );

    // 正常条目 repo-fi-a 不受连带破坏
    let loaded_a_intact = layout_load_in_dir(
        app_data.path(),
        Some("repo-fi-a".to_string()),
        WindowKind::Main,
    )
    .expect("load intact repo-fi-a");
    assert!(verify_layout_isolation_and_bounds("repo-fi-a", 0.22, &loaded_a_intact).is_ok());

    // 故障注入 B：构造非法坏值（NaN + 过窄窗口）逃逸，断言校验器必定拒绝
    let mut escaped_bad = loaded_b;
    escaped_bad.sidebar_ratio = f64::NAN;
    escaped_bad.width = 400;
    let bad_err = verify_layout_isolation_and_bounds("repo-fi-b", 0.16, &escaped_bad)
        .expect_err("invalid escaped layout bounds must be caught");
    assert!(bad_err.contains("invalid layout snapshot"));

    let panic_caught = std::panic::catch_unwind(|| {
        verify_layout_isolation_and_bounds("repo-fi-b", 0.16, &escaped_bad)
            .expect("escaped invalid layout must panic");
    });
    assert!(panic_caught.is_err());
}

// ============================================================================
// 故障注入反向证明 3（P0-07 / P0-09）：裸载荷信封缺失、无目标窗口、emit 失败与动作 ID 错绑必被捕获
// ============================================================================
#[test]
fn fault_injection_menu_action_envelope_and_target_window_must_be_caught() {
    // 1. 裸载荷（缺失 IpcEventEnvelope 的 eventName/seq/payload 外壳）无法通过信封反序列化契约
    let bare_payload = json!({
        "actionId": "view.ignore_whitespace",
        "repoId": "repo-fi-menu",
        "invocationId": "act-bare-1"
    });
    assert!(
        serde_json::from_value::<IpcEventEnvelope<ActionDispatchEventPayload>>(bare_payload)
            .is_err(),
        "bare action payload without IpcEventEnvelope must fail strict envelope decode"
    );

    // 2. 完整信封可通过精确反序列化且保留字段
    let valid_envelope =
        build_action_dispatch_envelope("view.ignore_whitespace", Some("repo-fi-menu".to_string()));
    let encoded = serde_json::to_value(&valid_envelope).expect("serialize envelope");
    let decoded: IpcEventEnvelope<ActionDispatchEventPayload> =
        serde_json::from_value(encoded).expect("decode full envelope");
    assert_eq!(decoded.event_name, ACTION_DISPATCH_EVENT);
    assert_eq!(decoded.payload.action_id, "view.ignore_whitespace");

    // 3. 无目标窗口与 emit 失败故障注入必被捕获
    let no_target_err =
        dispatch_action_envelope_to_targets("app.settings", None, &[], |_label, _env| Ok(()))
            .expect_err("dispatching with zero windows must fail");
    assert_eq!(no_target_err.code, AppErrorCode::Internal);

    let targets = vec![ActionTargetWindow {
        label: "main".to_string(),
        focused: true,
    }];
    let emit_fail_err =
        dispatch_action_envelope_to_targets("app.settings", None, &targets, |_label, _env| {
            Err("injected ipc emit error".to_string())
        })
        .expect_err("injected emit failure must propagate");
    assert_eq!(emit_fail_err.code, AppErrorCode::Internal);
    assert!(emit_fail_err.message.contains("injected ipc emit error"));
}

// ============================================================================
// Q0 / Q10 纯粹工具审计不变量（P1-09 完整文件清单与 .git 全字节前后对比 + P2-03 配置隔离）
// ============================================================================
#[test]
fn q0_q10_pure_tool_audit_invariants() {
    let repo = FixtureRepo::media_and_metadata(2026_1801);
    let locked_repo = FixtureRepo::with_index_lock(2026_1802);
    let app_data = ExclusiveTempDir::new("turret-q0-q10-data").expect("create app_data");

    // P2-03：核实临时仓库显式隔离了签名、Hooks、身份与缓存配置，无宿主全局配置泄漏
    repo.verify_isolated_local_config()
        .expect("Q0/Q10 fixture repo must isolate local git config");
    locked_repo
        .verify_isolated_local_config()
        .expect("locked fixture repo must isolate local git config");

    let repo_snapshot_before = capture_repo_tree_and_git_snapshot(repo.path());
    let index_fp_before =
        compute_index_fingerprint(&repo.path().join(".git")).expect("index fp before");
    let index_bytes_before = read_git_index_bytes(&repo);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo for Q0/Q10 audit");

        // 执行只读刷新、文本与图片 Diff 以及布局保存/读取
        let _refreshed = handle
            .refresh_snapshot(None)
            .await
            .expect("readonly refresh");
        let _img = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "assets/sample.png",
                DiffBasis::Staged,
                false,
                snap.state_version,
                snap.index_version,
                "req-q10-img",
            ),
        )
        .await
        .expect("readonly image diff");
        let _txt = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "docs/modify_rename_new.md",
                DiffBasis::Staged,
                false,
                snap.state_version,
                snap.index_version,
                "req-q10-txt",
            ),
        )
        .await
        .expect("readonly text diff");

        let custom_layout = LayoutSnapshot {
            repo_id: Some(snap.repo_id.clone()),
            ..LayoutSnapshot::default_main()
        };
        layout_save_in_dir(app_data.path(), custom_layout).expect("save layout to app_data");
        let _ = layout_load_in_dir(
            app_data.path(),
            Some(snap.repo_id.clone()),
            WindowKind::Main,
        )
        .expect("load layout from app_data");

        // 1. P1-09：对实际参与操作的完整仓库（工作区全部文件 + .git/config/HEAD/refs/index）执行字节级前后全量比对
        assert_repo_snapshot_unchanged(
            repo.path(),
            &repo_snapshot_before,
            "Q0/Q10 readonly scan, diff, and layout persistence",
        );

        // 2. 纯只读扫描与 Diff 绝不修改 .git/index 内容指纹
        let index_fp_after =
            compute_index_fingerprint(&repo.path().join(".git")).expect("index fp after");
        assert!(
            index_fp_before.content_equals(&index_fp_after),
            "readonly scan/diff must not alter .git/index fingerprint"
        );
        assert_eq!(read_git_index_bytes(&repo), index_bytes_before);

        // 3. 遇到外部 .git/index.lock 返回 ExternalLock 且锁文件原样保留
        let lock_file = locked_repo.path().join(".git").join("index.lock");
        let lock_bytes_before = fs::read(&lock_file).expect("read index.lock before");
        let (lock_handle, lock_snap) = manager
            .open_repo_handle(locked_repo.path(), None)
            .await
            .expect("open locked repo");
        let lock_err = lock_handle
            .execute_write(
                WriteOpRequest::new("op-q10-lock-check").with_expected_versions(
                    Some(lock_snap.state_version),
                    Some(lock_snap.index_version),
                ),
                None,
                |_ctx| async move { Ok::<(), turret_lib::ipc::AppError>(()) },
            )
            .await
            .expect_err("external index.lock must return ExternalLock");
        assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
        assert!(lock_file.is_file());
        assert_eq!(
            fs::read(&lock_file).expect("read index.lock after"),
            lock_bytes_before
        );

        let _ = release_image_previews_for_repo(&snap.repo_id);
    });

    // 4. 跨边界数据流严格遵循 35 个冻结 IPC 命令契约（M1.0 13 + M1.1 22，与 ipc-commands.json 双向差集为空）
    let contract_doc: Value =
        serde_json::from_str(IPC_COMMANDS_CONTRACT_JSON).expect("parse ipc-commands.json");
    let contract_cmds: BTreeSet<String> = contract_doc["commands"]
        .as_array()
        .expect("commands array")
        .iter()
        .map(|entry| entry["name"].as_str().expect("command name").to_string())
        .collect();
    let registered_cmds: BTreeSet<String> = REGISTERED_IPC_COMMANDS
        .iter()
        .map(|cmd| (*cmd).to_string())
        .collect();
    assert_eq!(contract_cmds.len(), 35);
    assert_eq!(
        registered_cmds, contract_cmds,
        "REGISTERED_IPC_COMMANDS must match frozen 35 IPC commands in ipc-commands.json"
    );
}

// ============================================================================
// 10I 回归 1（10C P0-01 & R2 P1-03）：配置型 hook.<name>.event=post-index-change 零触发、双标记分离与同 Git 二进制非隔离正对照
// ============================================================================
#[test]
fn regression_10i_config_hook_post_index_change_zero_trigger_during_ai_context() {
    let repo = FixtureRepo::normal_repo(2026_1901);
    repo.try_write_repo_file(
        "src/ai_context_isolated.rs",
        b"pub fn isolated_context_probe() -> usize { 42 }\n",
    )
    .expect("write staged target file");
    run_git_ok(&repo, &["add", "src/ai_context_isolated.rs"]);

    // 10I R2 P1-03：严格分离配置型 Hook 与传统 Hook 标记文件，杜绝单标记混淆触发来源
    let config_marker_path = repo.root_dir().join("post-index-change-config-hook.marker");
    let legacy_marker_path = repo.root_dir().join("post-index-change-legacy-hook.marker");
    let config_marker_posix = config_marker_path.to_string_lossy().replace('\\', "/");
    let legacy_marker_posix = legacy_marker_path.to_string_lossy().replace('\\', "/");

    let config_spy_cmd = if current_platform() == PlatformTarget::Windows {
        format!(
            "cmd /C echo config-triggered > \"{}\"",
            config_marker_path.display()
        )
    } else {
        format!("sh -c 'printf config-triggered > \"$1\"' _ '{config_marker_posix}'")
    };

    // 同时配置 Git 2.54+ 配置型 hook.<name>.event=post-index-change 与传统 hooks 目录脚本（分别写入不同标记）
    run_git_ok(
        &repo,
        &["config", "--local", "hook.spy.event", "post-index-change"],
    );
    run_git_ok(
        &repo,
        &["config", "--local", "hook.spy.command", &config_spy_cmd],
    );

    let legacy_hook = repo.isolated_hooks_path().join("post-index-change");
    fs::create_dir_all(legacy_hook.parent().expect("hooks parent"))
        .expect("ensure isolated hooks dir");
    fs::write(
        &legacy_hook,
        format!("#!/bin/sh\nprintf legacy-triggered > \"{legacy_marker_posix}\"\nexit 0\n"),
    )
    .expect("write legacy post-index-change hook");
    set_executable_permissions(&legacy_hook).expect("chmod post-index-change hook");

    let index_bytes_before = read_git_index_bytes(&repo);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, _snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo for AI context hook isolation");
        let fixed = handle.latest_fixed_index_snapshot();

        let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
            .await
            .expect("build_ai_commit_context must succeed with isolated GIT_DIR");
        assert_eq!(ctx.files.len(), 1);
        assert_eq!(ctx.files[0].repo_path, "src/ai_context_isolated.rs");
        assert!(ctx.prompt_text.contains("isolated_context_probe"));
    });

    assert!(
        !config_marker_path.exists(),
        "config-based post-index-change hook must NEVER fire during AI context materialization"
    );
    assert!(
        !legacy_marker_path.exists(),
        "legacy file-based post-index-change hook must NEVER fire during AI context materialization"
    );
    assert_eq!(
        read_git_index_bytes(&repo),
        index_bytes_before,
        "AI context extraction must remain strictly read-only on repository .git/index"
    );

    // 10I R2 P1-03 同 Git 二进制非隔离正对照：
    // 1) 先探测当前 Git 二进制是否原生支持配置型 Hook（Git 2.54+ 或 `git hook list post-index-change` 列出 spy）
    let hook_list_out = repo
        .git_command(&["hook", "list", "post-index-change"])
        .output()
        .expect("probe git hook list capability");
    let hook_list_reports_spy = hook_list_out.status.success()
        && String::from_utf8_lossy(&hook_list_out.stdout).contains("spy");

    let version_out = run_git_ok(&repo, &["--version"]);
    let version_str = String::from_utf8_lossy(&version_out.stdout);
    let version_ge_2_54 = version_str
        .split_whitespace()
        .find(|token| token.as_bytes().first().is_some_and(u8::is_ascii_digit))
        .and_then(|ver| {
            let mut nums = ver.split('.');
            let major = nums.next()?.parse::<u32>().ok()?;
            let minor_raw = nums.next()?;
            let minor_digits: String = minor_raw.chars().take_while(char::is_ascii_digit).collect();
            let minor = minor_digits.parse::<u32>().ok()?;
            Some((major, minor) >= (2, 54))
        })
        .unwrap_or(false);
    let git_supports_config_hooks = hook_list_reports_spy || version_ge_2_54;

    // 2) 使用同一 Git 二进制对真实仓库执行非隔离写索引（git add），验证 Hook 在非隔离路径真实触发
    repo.try_write_repo_file(
        "src/positive_control_probe.txt",
        b"trigger post-index-change on non-isolated index write\n",
    )
    .expect("write positive control probe file");
    run_git_ok(&repo, &["add", "src/positive_control_probe.txt"]);

    // 传统 post-index-change Hook 必须在非隔离写索引下真实触发并仅写入传统标记
    assert!(
        legacy_marker_path.exists(),
        "non-isolated positive control with the same Git binary must trigger legacy post-index-change hook"
    );
    assert_eq!(
        fs::read_to_string(&legacy_marker_path).expect("read legacy hook marker"),
        "legacy-triggered"
    );

    // 确认非隔离 Git 能直接读到仓库本地配置型 Hook 定义
    let local_event = String::from_utf8_lossy(
        &run_git_ok(&repo, &["config", "--local", "--get", "hook.spy.event"]).stdout,
    )
    .trim()
    .to_string();
    let local_cmd = String::from_utf8_lossy(
        &run_git_ok(&repo, &["config", "--local", "--get", "hook.spy.command"]).stdout,
    )
    .trim()
    .to_string();
    assert_eq!(local_event, "post-index-change");
    assert_eq!(local_cmd, config_spy_cmd);

    if git_supports_config_hooks {
        // Git 2.54+ 支持配置型 Hook 时，非隔离写索引必须同步触发配置型 Hook 并写入独立标记
        assert!(
            config_marker_path.exists(),
            "non-isolated positive control on config-hook-capable Git binary must trigger hook.spy.command"
        );
        assert!(fs::read_to_string(&config_marker_path)
            .expect("read config hook marker")
            .contains("config-triggered"));
    } else {
        // Git < 2.54 不执行配置型 Hook 时，确认传统 Hook 绝未误写配置型 Hook 独立标记
        assert!(
            !config_marker_path.exists(),
            "legacy hook positive control must not cross-contaminate separate config-hook marker"
        );
    }
}

// ============================================================================
// 10I 回归 2（10B P0-02）：.git 指针路径尾随空格保留与快照读取身份漂移返回 StaleState
// ============================================================================
#[test]
fn regression_10i_dot_git_trailing_space_and_snapshot_drift_stale_state() {
    let repo_a = FixtureRepo::normal_repo(2026_1902);
    let repo_b = FixtureRepo::normal_repo(2026_1903);

    repo_a
        .try_write_repo_file("notes.txt", b"repo-a-base\n")
        .expect("write repo-a notes");
    run_git_ok(&repo_a, &["add", "notes.txt"]);
    run_git_ok(&repo_a, &["commit", "-m", "chore: baseline notes"]);
    repo_a
        .try_write_repo_file("notes.txt", b"repo-a-base\nrepo-a-staged\n")
        .expect("write repo-a staged");
    run_git_ok(&repo_a, &["add", "notes.txt"]);
    repo_a
        .try_write_repo_file(
            "notes.txt",
            b"repo-a-base\nrepo-a-staged\nrepo-a-unstaged\n",
        )
        .expect("write repo-a unstaged");

    // 将 repo_a 的 .git 目录迁移至独立目录：非 Windows 平台显式保留目录名尾随空格
    let moved_git_name = if current_platform() == PlatformTarget::Windows {
        "sep-gitdir"
    } else {
        "sep-gitdir "
    };
    let moved_git_dir = repo_a.root_dir().join(moved_git_name);
    fs::rename(repo_a.path().join(".git"), &moved_git_dir)
        .expect("move repo_a .git dir to external gitdir");
    let pointer_a = format!("gitdir: {}\n", moved_git_dir.display());
    fs::write(repo_a.path().join(".git"), &pointer_a).expect("write .git pointer for repo_a");

    // 1. 验证 resolve_git_paths 完整保留 gitdir 指针中的尾随空格（不 trim）
    let resolved = resolve_git_paths(repo_a.path())
        .expect("resolve_git_paths must succeed for external gitdir pointer");
    assert_eq!(
        fs::canonicalize(&resolved.git_dir).expect("canonical resolved git_dir"),
        fs::canonicalize(&moved_git_dir).expect("canonical moved git_dir")
    );
    if current_platform() != PlatformTarget::Windows {
        assert!(
            resolved.git_dir.to_string_lossy().ends_with(' '),
            "resolved git_dir must preserve trailing space: {}",
            resolved.git_dir.display()
        );
    }

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) = manager
            .open_repo_handle(repo_a.path(), None)
            .await
            .expect("open repo_a via trailing-space .git pointer");
        let fixed = handle.latest_fixed_index_snapshot();

        // 2. 首次读取成功并写入 Diff 会话缓存
        let initial_diff = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "notes.txt",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-10i-drift-initial",
            ),
        )
        .await
        .expect("initial diff read through trailing-space .git pointer must succeed");
        assert_eq!(initial_diff.kind, DiffKind::Text);

        // 3. 将 repo_a 工作区的 .git 指针篡改为指向独立仓 repo_b（模拟仓库身份漂移）
        let pointer_b = format!("gitdir: {}\n", repo_b.path().join(".git").display());
        fs::write(repo_a.path().join(".git"), &pointer_b)
            .expect("overwrite repo_a .git pointer to simulate identity drift");

        // 缓存命中路径（read_file_diff）必须复核身份并返回 StaleState，绝不返回旧仓缓存
        let cached_drift_err = read_file_diff(
            &handle,
            make_diff_req(
                &snap.repo_id,
                "notes.txt",
                DiffBasis::Unstaged,
                false,
                snap.state_version,
                snap.index_version,
                "req-10i-drift-cached",
            ),
        )
        .await
        .expect_err("read_file_diff after .git identity drift must return StaleState");
        assert_eq!(cached_drift_err.code, AppErrorCode::StaleState);

        // 固定快照读取路径（Staged / Unstaged）同样必须拒绝并返回 StaleState
        let fixed_staged_err = read_raw_diff_for_fixed_snapshot(
            &fixed,
            RawDiffBasis::Staged,
            Some("notes.txt"),
            &env_state,
            None,
        )
        .await
        .expect_err("fixed staged diff after .git drift must return StaleState");
        assert_eq!(fixed_staged_err.code, AppErrorCode::StaleState);

        let fixed_unstaged_err = read_raw_diff_for_fixed_snapshot(
            &fixed,
            RawDiffBasis::Unstaged,
            Some("notes.txt"),
            &env_state,
            None,
        )
        .await
        .expect_err("fixed unstaged diff after .git drift must return StaleState");
        assert_eq!(fixed_unstaged_err.code, AppErrorCode::StaleState);
    });
}

// ============================================================================
// 10I 回归 3（10D R2-NEW-P0-01）：OPENAI_API_KEY / X-Api-Key 在 Hook 成功与失败全路径均零泄露
// ============================================================================
#[test]
fn regression_10i_hook_output_secret_redaction_success_and_failure() {
    // 1. 直接验证 ipc::sanitize_diagnostic 对环境变量与连字符请求头凭据脱敏且不误伤普通词
    let raw_diag = concat!(
        "OPENAI_API_KEY=sk-direct-11111 ",
        "OPENAI_API_KEY_PROD=sk-direct-22222 ",
        "X-Api-Key: hdr-direct-33333 ",
        "X-Auth-Token: tok-direct-44444 ",
        "normal words: tokenize keyboard"
    );
    let cleaned = sanitize_diagnostic(raw_diag);
    for leaked in [
        "sk-direct-11111",
        "sk-direct-22222",
        "hdr-direct-33333",
        "tok-direct-44444",
    ] {
        assert!(
            !cleaned.contains(leaked),
            "leaked secret '{leaked}' in: {cleaned}"
        );
    }
    assert!(cleaned.contains("[REDACTED]"));
    assert!(cleaned.contains("tokenize"));
    assert!(cleaned.contains("keyboard"));

    // 2. 真实 Git commit Hook 成功与失败双路径全链路零泄露（HookOutputSink + outcome + AppError）
    let repo = FixtureRepo::normal_repo(2026_1904);
    let pre_hook = repo.isolated_hooks_path().join("pre-commit");
    fs::create_dir_all(pre_hook.parent().expect("hooks dir")).expect("create hooks dir");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open hook secret redaction repo");

        // 2a. Hook 成功路径（exit 0）
        fs::write(
            &pre_hook,
            "#!/bin/sh\necho \"OPENAI_API_KEY=sk-10i-ok-secret-11111\"\necho \"X-Api-Key: hdr-10i-ok-22222\" >&2\necho \"X-Auth-Token: tok-10i-ok-33333\" >&2\nexit 0\n",
        )
        .expect("write succeeding secret hook");
        set_executable_permissions(&pre_hook).expect("chmod succeeding hook");

        repo.try_write_repo_file("hook_ok.txt", b"ok content\n")
            .expect("write hook_ok.txt");
        let s0 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let s1 = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: s0.repo_id.clone(),
                paths: vec!["hook_ok.txt".to_string()],
                operation_id: "op-10i-hook-stage-ok".to_string(),
                expected_state_version: s0.state_version,
                expected_index_version: s0.index_version,
            },
            None,
        )
        .await
        .expect("stage hook_ok.txt");

        let ok_sink_lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let ok_sink_ref = Arc::clone(&ok_sink_lines);
        let ok_sink: HookOutputSink = Arc::new(move |line: &str| {
            ok_sink_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line.to_string());
        });

        let ok_outcome = commit(
            &handle,
            CommitRequest {
                repo_id: s1.repo_id.clone(),
                subject: "chore: verify hook success redaction".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-10i-hook-commit-ok".to_string(),
                expected_state_version: s1.state_version,
                expected_index_version: s1.index_version,
            },
            Some(ok_sink),
            None,
        )
        .await
        .expect("commit with succeeding hook must succeed");

        let ok_sink_joined = ok_sink_lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .join("\n");
        for surface in [
            ok_sink_joined.as_str(),
            ok_outcome.hook_stdout.as_str(),
            ok_outcome.hook_stderr.as_str(),
        ] {
            assert!(!surface.contains("sk-10i-ok-secret-11111"));
            assert!(!surface.contains("hdr-10i-ok-22222"));
            assert!(!surface.contains("tok-10i-ok-33333"));
        }
        assert!(ok_sink_joined.contains("[REDACTED]"));
        assert!(ok_outcome.hook_stdout.contains("[REDACTED]") || ok_outcome.hook_stderr.contains("[REDACTED]"));
        assert!(ok_outcome.hook_stderr.contains("[REDACTED]"));

        // 2b. Hook 失败路径（exit 1）
        fs::write(
            &pre_hook,
            "#!/bin/sh\necho \"OPENAI_API_KEY=sk-10i-fail-secret-44444\"\necho \"X-Api-Key: hdr-10i-fail-55555\" >&2\nexit 1\n",
        )
        .expect("write failing secret hook");
        set_executable_permissions(&pre_hook).expect("chmod failing hook");

        repo.try_write_repo_file("hook_fail.txt", b"fail content\n")
            .expect("write hook_fail.txt");
        let s2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let s3 = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: s2.repo_id.clone(),
                paths: vec!["hook_fail.txt".to_string()],
                operation_id: "op-10i-hook-stage-fail".to_string(),
                expected_state_version: s2.state_version,
                expected_index_version: s2.index_version,
            },
            None,
        )
        .await
        .expect("stage hook_fail.txt");

        let fail_sink_lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let fail_sink_ref = Arc::clone(&fail_sink_lines);
        let fail_sink: HookOutputSink = Arc::new(move |line: &str| {
            fail_sink_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line.to_string());
        });

        let fail_err = commit(
            &handle,
            CommitRequest {
                repo_id: s3.repo_id.clone(),
                subject: "chore: verify hook failure redaction".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-10i-hook-commit-fail".to_string(),
                expected_state_version: s3.state_version,
                expected_index_version: s3.index_version,
            },
            Some(fail_sink),
            None,
        )
        .await
        .expect_err("commit with failing hook must return HookFailed");

        assert_eq!(fail_err.code, AppErrorCode::HookFailed);
        let fail_sink_joined = fail_sink_lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .join("\n");
        let err_stderr = fail_err
            .details
            .as_ref()
            .and_then(|d| d.get("stderr"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let err_details_json = fail_err
            .details
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        for surface in [
            fail_sink_joined.as_str(),
            fail_err.message.as_str(),
            err_stderr,
            err_details_json.as_str(),
        ] {
            assert!(!surface.contains("sk-10i-fail-secret-44444"));
            assert!(!surface.contains("hdr-10i-fail-55555"));
        }
        assert!(fail_sink_joined.contains("[REDACTED]"));
        assert!(fail_err.message.contains("[REDACTED]") || err_stderr.contains("[REDACTED]"));
    });
}

// ============================================================================
// 10I 回归 4（10F P0-03 + 10A P0-02）：布局多窗口乐观并发拒绝旧窗口覆盖 + 夹具 Git 顶层选项/组合短选项校验
// ============================================================================
#[test]
fn regression_10i_layout_multi_window_optimistic_concurrency_and_fixture_guard() {
    // 1. 布局 writerId + writeEpoch + writeSequence 多窗口乐观并发控制
    let app_data = ExclusiveTempDir::new("turret-10i-layout-occ").expect("create layout dir");

    let mut win_a_v1 = LayoutSnapshot {
        repo_id: Some("repo-10i-occ".to_string()),
        sidebar_ratio: 0.22,
        middle_ratio: 0.44,
        right_ratio: 0.34,
        write_sequence: Some(1),
        writer_id: Some("window-a".to_string()),
        write_epoch: Some(1),
        ..LayoutSnapshot::default_main()
    };
    layout_save_in_dir(app_data.path(), win_a_v1.clone()).expect("window-a initial save ok");

    // 窗口 B 读取后携带已确认基线 (window-a, 1, 1) 与严格递增的 writeEpoch=2 & writeSequence=2 合法接管
    let win_b_v2 = LayoutSnapshot {
        repo_id: Some("repo-10i-occ".to_string()),
        sidebar_ratio: 0.30,
        middle_ratio: 0.40,
        right_ratio: 0.30,
        write_sequence: Some(2),
        writer_id: Some("window-b".to_string()),
        write_epoch: Some(2),
        expected_base_writer_id: Some("window-a".to_string()),
        expected_base_epoch: Some(1),
        expected_base_sequence: Some(1),
        ..LayoutSnapshot::default_main()
    };
    layout_save_in_dir(app_data.path(), win_b_v2.clone()).expect("window-b takeover save ok");

    // 窗口 A 使用旧代次 (epoch=1, seq=2) 或同代次 (epoch=2, seq=3) 尝试回写 -> 均必须被 StaleState 拒绝
    win_a_v1.sidebar_ratio = 0.16;
    win_a_v1.middle_ratio = 0.48;
    win_a_v1.right_ratio = 0.36;
    win_a_v1.write_sequence = Some(2);
    win_a_v1.write_epoch = Some(1);
    let stale_old_epoch = layout_save_in_dir(app_data.path(), win_a_v1.clone())
        .expect_err("stale window-a with old epoch must be rejected");
    assert_eq!(stale_old_epoch.code, AppErrorCode::StaleState);
    assert_eq!(
        stale_old_epoch
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some("stale_layout_writer")
    );

    win_a_v1.write_sequence = Some(3);
    win_a_v1.write_epoch = Some(2);
    let stale_same_epoch = layout_save_in_dir(app_data.path(), win_a_v1)
        .expect_err("different writer with non-incremented epoch must be rejected");
    assert_eq!(stale_same_epoch.code, AppErrorCode::StaleState);
    assert_eq!(
        stale_same_epoch
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some("stale_layout_writer")
    );

    // 未携带 writerId 的写入试图覆盖已绑定 writerId 的槽位 -> 同样必须被拒绝
    let unidentified = LayoutSnapshot {
        repo_id: Some("repo-10i-occ".to_string()),
        sidebar_ratio: 0.25,
        middle_ratio: 0.45,
        right_ratio: 0.30,
        write_sequence: Some(99),
        writer_id: None,
        write_epoch: None,
        ..LayoutSnapshot::default_main()
    };
    let unid_err = layout_save_in_dir(app_data.path(), unidentified)
        .expect_err("unidentified writer must not overwrite versioned writer slot");
    assert_eq!(unid_err.code, AppErrorCode::StaleState);

    // 校验磁盘保留的是窗口 B 的布局与元数据，绝不被旧窗口覆盖
    let reloaded = layout_load_in_dir(
        app_data.path(),
        Some("repo-10i-occ".to_string()),
        WindowKind::Main,
    )
    .expect("reload intact window-b layout");
    assert!((reloaded.sidebar_ratio - 0.30).abs() < 1e-6);
    assert_eq!(reloaded.writer_id.as_deref(), Some("window-b"));
    assert_eq!(reloaded.write_epoch, Some(2));
    assert_eq!(reloaded.write_sequence, Some(2));

    // 2. 10A P0-02：fixtures.rs Git 写前仓界校验同步加固验证
    let guard_repo = FixtureRepo::normal_repo(2026_1905);
    let outside = ExclusiveTempDir::new("turret-10i-fixture-outside").expect("create outside dir");
    let ext_shallow = outside.path().join("shallow.file");
    let ext_wt = outside.path().join("escaped_wt");
    let ext_clone = outside.path().join("escaped_clone");
    let ext_shallow_str = ext_shallow.to_string_lossy().into_owned();
    let ext_wt_str = ext_wt.to_string_lossy().into_owned();
    let ext_clone_str = ext_clone.to_string_lossy().into_owned();

    // 未识别顶层长选项 --shallow-file 必须直接拒绝，绝不静默跳过
    let shallow_err = guard_repo
        .try_git_command(&["--shallow-file", &ext_shallow_str, "status"])
        .expect_err("unrecognized --shallow-file must be rejected");
    assert!(
        shallow_err.contains("unsupported git top-level"),
        "unexpected shallow-file error: {shallow_err}"
    );
    assert!(guard_repo
        .try_git_command(&["--unknown-top-opt", "arg", "status"])
        .is_err());

    // 组合短选项 worktree add -fb review <ext> HEAD 与 clone -qb main . <ext> 必须正确消费参数并拦截仓外目标
    assert!(guard_repo
        .try_git_command(&["worktree", "add", "-fb", "review", &ext_wt_str, "HEAD"])
        .is_err());
    assert!(guard_repo
        .try_git_command(&["clone", "-qb", "main", ".", &ext_clone_str])
        .is_err());
    assert!(!ext_wt.exists());
    assert!(!ext_clone.exists());

    // 合法仓内组合短选项应正常放行
    let in_root_wt = guard_repo.root_dir().join("valid_wt_fb");
    let in_root_wt_str = in_root_wt.to_string_lossy().into_owned();
    run_git_ok(
        &guard_repo,
        &[
            "worktree",
            "add",
            "-fb",
            "review-10i",
            &in_root_wt_str,
            "HEAD",
        ],
    );
    assert!(in_root_wt.join(".git").is_file());

    let in_root_clone = guard_repo.root_dir().join("valid_clone_qb");
    let in_root_clone_str = in_root_clone.to_string_lossy().into_owned();
    run_git_ok(
        &guard_repo,
        &["clone", "-qb", "main", ".", &in_root_clone_str],
    );
    assert!(in_root_clone.join(".git").is_dir());

    // 10I R2 P0-03：git init-db 别名与 git init 统一拦截仓外目标目录、--separate-git-dir 与 --template
    let ext_init_db = outside.path().join("escaped_init_db");
    let ext_init_db_sep = outside.path().join("escaped_init_db_sep");
    let ext_init_db_tpl = outside.path().join("escaped_init_db_tpl");
    let ext_init_db_str = ext_init_db.to_string_lossy().into_owned();
    let ext_init_db_sep_str = ext_init_db_sep.to_string_lossy().into_owned();
    let ext_init_db_tpl_str = ext_init_db_tpl.to_string_lossy().into_owned();
    let in_root_init_db = guard_repo.root_dir().join("valid_init_db_in_root");
    let in_root_init_db_str = in_root_init_db.to_string_lossy().into_owned();

    assert!(guard_repo
        .try_git_command(&["init", &ext_init_db_str])
        .is_err());
    assert!(guard_repo
        .try_git_command(&["init-db", &ext_init_db_str])
        .is_err());
    assert!(guard_repo
        .try_git_command(&["init-db", "--bare", &ext_init_db_str])
        .is_err());
    assert!(guard_repo
        .try_git_command(&["init-db", "--", &ext_init_db_str])
        .is_err());
    assert!(guard_repo
        .try_git_command(&["init-db", "../../escaped_init_db_rel"])
        .is_err());
    assert!(guard_repo
        .try_git_command(&[
            "init-db",
            "--separate-git-dir",
            &ext_init_db_sep_str,
            &in_root_init_db_str,
        ])
        .is_err());
    assert!(guard_repo
        .try_git_command(&[
            "init-db",
            "--template",
            &ext_init_db_tpl_str,
            &in_root_init_db_str,
        ])
        .is_err());
    assert!(!ext_init_db.exists());
    assert!(!ext_init_db_sep.exists());

    // 合法仓内 init-db 目标应正常放行并初始化在夹具根目录内
    run_git_ok(
        &guard_repo,
        &["init-db", "--template=", "-b", "main", &in_root_init_db_str],
    );
    assert!(in_root_init_db.join(".git").is_dir());
}

// ============================================================================
// 10I 回归 5（10F P0-N01 + 10C P1-01）：后端重命名单路径成对撤销兜底 + 暂存文件-目录祖先冲突阻断
// ============================================================================
#[test]
fn regression_10i_rename_single_path_unstage_fallback_and_stage_ancestor_conflict() {
    let repo = FixtureRepo::normal_repo(2026_1906);
    repo.try_write_repo_file(
        "src/old_mod.rs",
        b"pub fn mod_identity() -> &'static str {\n    \"turret-10i-rename-pair\"\n}\n",
    )
    .expect("write src/old_mod.rs");
    repo.try_write_repo_file("d", b"tracked-file-d\n")
        .expect("write tracked file d");
    repo.try_write_repo_file("dir_item/child.txt", b"tracked-child\n")
        .expect("write dir_item/child.txt");
    run_git_ok(&repo, &["add", "src/old_mod.rs", "d", "dir_item/child.txt"]);
    run_git_ok(
        &repo,
        &["commit", "-m", "chore: seed rename and d/f baseline"],
    );

    // 暂存重命名 src/old_mod.rs -> src/new_mod.rs
    run_git_ok(&repo, &["mv", "src/old_mod.rs", "src/new_mod.rs"]);

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let (handle, snap1) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open rename & d/f repo");
        assert!(snap1.files.iter().any(|f| {
            f.repo_path == "src/new_mod.rs"
                && f.index_status == FileChangeStatus::Renamed
                && f.old_path.as_deref() == Some("src/old_mod.rs")
        }));

        // 1a. 仅传入新路径触发 unstage_paths：后端必须自动补齐 [old_path, new_path]，零孤立暂存删除
        let snap_after_new = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["src/new_mod.rs".to_string()],
                operation_id: "op-10i-unstage-rename-new".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("unstage rename with single new_path must pair old_path");
        assert!(!snap_after_new.allowed_actions.has_staged_changes);
        assert!(
            String::from_utf8_lossy(
                &run_git_ok(&repo, &["diff", "--cached", "--name-only"]).stdout
            )
            .trim()
            .is_empty(),
            "unstaging rename by new_path only must leave zero orphan staged entries"
        );

        // 1b. 重新暂存重命名后仅传入旧路径触发 unstage_paths：零孤立暂存新增
        run_git_ok(&repo, &["rm", "--cached", "src/old_mod.rs"]);
        run_git_ok(&repo, &["add", "src/new_mod.rs"]);
        let snap2 = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh re-staged rename");
        let snap_after_old = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["src/old_mod.rs".to_string()],
                operation_id: "op-10i-unstage-rename-old".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect("unstage rename with single old_path must pair new_path");
        assert!(!snap_after_old.allowed_actions.has_staged_changes);
        assert!(
            String::from_utf8_lossy(
                &run_git_ok(&repo, &["diff", "--cached", "--name-only"]).stdout
            )
            .trim()
            .is_empty(),
            "unstaging rename by old_path only must leave zero orphan staged entries"
        );

        // 2. 暂存双向文件-目录祖先冲突阻断（不改写 Index）
        // 方向 A：删除工作区文件 d 并替换为目录 d/private.txt，仅暂存 d/private.txt 必被 RepoConflict 拒绝
        fs::remove_file(repo.path().join("d")).expect("remove tracked file d in worktree");
        repo.try_write_repo_file("d/private.txt", b"child-under-d\n")
            .expect("write d/private.txt");

        // 方向 B：删除工作区目录 dir_item 并替换为普通文件 dir_item，仅暂存 dir_item 必被 RepoConflict 拒绝
        fs::remove_dir_all(repo.path().join("dir_item"))
            .expect("remove tracked dir_item in worktree");
        repo.try_write_repo_file("dir_item", b"file-replacing-dir\n")
            .expect("write file dir_item");

        let snap_df = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh d/f state");
        let index_before_df = read_git_index_bytes(&repo);

        let err_dir_a = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: snap_df.repo_id.clone(),
                paths: vec!["d/private.txt".to_string()],
                operation_id: "op-10i-df-a-reject".to_string(),
                expected_state_version: snap_df.state_version,
                expected_index_version: snap_df.index_version,
            },
            None,
        )
        .await
        .expect_err("staging d/private.txt without selecting ancestor file d must be blocked");
        assert_eq!(err_dir_a.code, AppErrorCode::RepoConflict);
        assert_eq!(
            err_dir_a
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str),
            Some("file_directory_ancestor_conflict")
        );

        let cur_snap = handle.latest_snapshot();
        let err_dir_b = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: cur_snap.repo_id.clone(),
                paths: vec!["dir_item".to_string()],
                operation_id: "op-10i-df-b-reject".to_string(),
                expected_state_version: cur_snap.state_version,
                expected_index_version: cur_snap.index_version,
            },
            None,
        )
        .await
        .expect_err("staging file dir_item without selecting tracked children must be blocked");
        assert_eq!(err_dir_b.code, AppErrorCode::RepoConflict);
        assert_eq!(
            err_dir_b
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str),
            Some("file_directory_ancestor_conflict")
        );

        // 两次拒绝后 Index 字节完全未被改写
        assert_eq!(read_git_index_bytes(&repo), index_before_df);

        // 显式同时选中双方 ["d", "d/private.txt"] 时允许成功暂存
        let snap_joint = handle.latest_snapshot();
        let _after_joint = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: snap_joint.repo_id.clone(),
                paths: vec!["d".to_string(), "d/private.txt".to_string()],
                operation_id: "op-10i-df-a-joint".to_string(),
                expected_state_version: snap_joint.state_version,
                expected_index_version: snap_joint.index_version,
            },
            None,
        )
        .await
        .expect("explicit joint stage of ancestor and child must succeed");
        let ls_d_child = String::from_utf8_lossy(
            &run_git_ok(&repo, &["ls-files", "--", "d/private.txt"]).stdout,
        )
        .into_owned();
        assert_eq!(ls_d_child.trim(), "d/private.txt");
    });
}

// ============================================================================
// 10I 端到端主链路集成验收：
// 重启布局恢复 -> 外部修改刷新 -> 半选双基准 Diff -> AI 流式生成后用户手改保留
// -> Hook 拒绝保稿再提交 -> 重读 HEAD 校验 -> 冲突状态机退出（Continue / Skip / Abort）
// ============================================================================
#[test]
fn e2e_10i_main_workflow_integration_acceptance() {
    let app_data = ExclusiveTempDir::new("turret-10i-e2e-data").expect("create e2e app_data");
    let repo = FixtureRepo::normal_repo(2026_1910);
    repo.try_write_repo_file("src/flow.rs", b"pub const VERSION: u32 = 1;\n")
        .expect("seed src/flow.rs");
    run_git_ok(&repo, &["add", "src/flow.rs"]);
    run_git_ok(&repo, &["commit", "-m", "chore: seed e2e flow"]);

    let hang_script = SseScript::new()
        .with_status(200, "OK")
        .push_chunk_str(
            &make_sse_chunk("feat: ai draft before manual override\n"),
            Duration::ZERO,
        )
        .with_hang_after_chunks(true)
        .with_io_timeout(Duration::from_secs(5));
    let sse_server = MockSseServer::start_sequence(vec![hang_script]).expect("start local SSE");

    let backend = Arc::new(CountingMemoryKeychain::new());
    let keychain = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-10i-e2e-mock-key"),
            &sse_server.url("/v1"),
        )
        .expect("seed keychain key with bound endpoint");

    let ai_cfg = AiClientConfig {
        base_url: sse_server.url("/v1"),
        model: "local-e2e-model".to_string(),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 3_000,
        keychain_account: "default".to_string(),
        ..AiClientConfig::default()
    };

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let initial_snap = commands::repo_open(repo.path().to_string_lossy().into_owned())
            .await
            .expect("open e2e repo via shared commands");
        let guard = SharedRepoGuard::new(initial_snap.repo_id.clone());
        let handle = RepoManager::shared()
            .get_handle(&initial_snap.repo_id)
            .expect("get shared handle");

        // 1. 重启布局恢复（含 writerId / writeEpoch / writeSequence 完整往返）
        let saved_layout = LayoutSnapshot {
            repo_id: Some(initial_snap.repo_id.clone()),
            window_kind: WindowKind::Main,
            display_id: Some("e2e-display-1".to_string()),
            x: 80,
            y: 60,
            width: 1440,
            height: 920,
            sidebar_width: 288,
            right_panel_width: 504,
            sidebar_ratio: 0.20,
            middle_ratio: 0.45,
            right_ratio: 0.35,
            working_copy_composer_ratio: 0.32,
            write_sequence: Some(1),
            writer_id: Some("e2e-main-window".to_string()),
            write_epoch: Some(1),
            ..LayoutSnapshot::default_main()
        };
        layout_save_in_dir(app_data.path(), saved_layout.clone()).expect("save e2e layout");
        let restored_layout = layout_load_in_dir(
            app_data.path(),
            Some(initial_snap.repo_id.clone()),
            WindowKind::Main,
        )
        .expect("restore e2e layout after restart");
        assert_eq!(restored_layout, saved_layout);

        // 2. 外部修改文件 -> refresh_snapshot 捕获变更并推进 state_version
        repo.try_write_repo_file("src/flow.rs", b"pub const VERSION: u32 = 2;\n")
            .expect("external edit v2");
        let snap_ext = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh after external modification");
        assert!(snap_ext.state_version > initial_snap.state_version);
        assert!(snap_ext.files.iter().any(
            |f| f.repo_path == "src/flow.rs" && f.worktree_status == FileChangeStatus::Modified
        ));

        // 3. 暂存 v2 并继续修改工作区为 v3 -> 半选双基准 Diff（Staged = v1->v2, Unstaged = v2->v3）
        let snap_staged = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: snap_ext.repo_id.clone(),
                paths: vec!["src/flow.rs".to_string()],
                operation_id: "op-10i-e2e-stage-v2".to_string(),
                expected_state_version: snap_ext.state_version,
                expected_index_version: snap_ext.index_version,
            },
            None,
        )
        .await
        .expect("stage v2");
        assert!(snap_staged.allowed_actions.has_staged_changes);
        repo.try_write_repo_file("src/flow.rs", b"pub const VERSION: u32 = 3;\n")
            .expect("edit worktree to v3 for half-staged");
        let snap_half = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh half-staged");
        let half_entry = snap_half
            .files
            .iter()
            .find(|f| f.repo_path == "src/flow.rs")
            .expect("half-staged src/flow.rs");
        assert!(is_partially_staged(half_entry));

        let staged_diff = read_file_diff(
            &handle,
            make_diff_req(
                &snap_half.repo_id,
                "src/flow.rs",
                DiffBasis::Staged,
                false,
                snap_half.state_version,
                snap_half.index_version,
                "req-10i-e2e-staged",
            ),
        )
        .await
        .expect("read staged diff");
        let unstaged_diff = read_file_diff(
            &handle,
            make_diff_req(
                &snap_half.repo_id,
                "src/flow.rs",
                DiffBasis::Unstaged,
                false,
                snap_half.state_version,
                snap_half.index_version,
                "req-10i-e2e-unstaged",
            ),
        )
        .await
        .expect("read unstaged diff");

        let staged_text: String = staged_diff
            .lines
            .iter()
            .map(|l| l.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let unstaged_text: String = unstaged_diff
            .lines
            .iter()
            .map(|l| l.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(staged_text.contains("VERSION: u32 = 2") && !staged_text.contains("= 3"));
        assert!(unstaged_text.contains("VERSION: u32 = 3") && !unstaged_text.contains("= 1"));

        // 4. AI 流式生成中用户手动改写 -> 立即取消流式生成并完整保留用户手改提交草稿
        let ai_req_id = "e2e-10i-ai-req-001".to_string();
        let captured_frames = Arc::new(Mutex::new(Vec::<IpcStreamFrame>::new()));
        let captured_cb = Arc::clone(&captured_frames);
        let ai_req = AiGenerateCommitRequest {
            repo_id: snap_half.repo_id.clone(),
            request_id: ai_req_id.clone(),
            operation_id: "op-10i-e2e-ai".to_string(),
            index_version: snap_half.index_version,
            commit_mode: AiCommitMode::Normal,
            base_oid: snap_half.head_oid.clone(),
            draft_revision: 1,
            config_version: None,
            expected_base_url: None,
            expected_model: None,
        };
        let ai_cfg_clone = ai_cfg.clone();
        let ai_task = tokio::spawn(async move {
            commands::ai_generate_commit_message_with_sink(
                ai_req,
                &ai_cfg_clone,
                AiContextOptions::default(),
                &keychain,
                move |frame| {
                    captured_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(frame);
                },
            )
            .await
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let saw_delta = captured_frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|f| matches!(f, IpcStreamFrame::Delta { .. }));
            if saw_delta && shared_ai_session_registry().contains(&ai_req_id) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for e2e AI delta"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // 模拟用户手动编辑草稿并中止 AI 流
        let user_manual_subject = "feat(e2e): preserve manual edit after cancelling AI stream";
        let user_manual_body =
            "Verified end-to-end draft retention across AI cancel and pre-commit hook retry.";
        commands::ai_cancel_generation(ai_req_id.clone())
            .expect("cancel active AI generation on manual edit");
        let ai_err = ai_task
            .await
            .expect("join AI task")
            .expect_err("cancelled AI task must return Cancelled");
        assert_eq!(ai_err.code, AppErrorCode::Cancelled);
        assert!(!shared_ai_session_registry().contains(&ai_req_id));

        // 5. pre-commit Hook 拒绝提交 -> 返回 HookFailed 保留手改草稿 -> 修复钩子后原稿再提交成功
        let pre_hook = repo.isolated_hooks_path().join("pre-commit");
        fs::create_dir_all(pre_hook.parent().expect("hooks dir")).expect("ensure hooks dir");
        fs::write(
            &pre_hook,
            "#!/bin/sh\necho 'lint failed temporarily' >&2\nexit 1\n",
        )
        .expect("write rejecting pre-commit hook");
        set_executable_permissions(&pre_hook).expect("chmod rejecting pre-commit");

        let hook_err = commit(
            &handle,
            CommitRequest {
                repo_id: snap_half.repo_id.clone(),
                subject: user_manual_subject.to_string(),
                body: user_manual_body.to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-10i-e2e-commit-rejected".to_string(),
                expected_state_version: snap_half.state_version,
                expected_index_version: snap_half.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("rejecting pre-commit must return HookFailed");
        assert_eq!(hook_err.code, AppErrorCode::HookFailed);

        // 修复 Hook 后使用保留的同一份用户手改草稿重新提交
        fs::write(&pre_hook, "#!/bin/sh\necho 'hook passed' >&2\nexit 0\n")
            .expect("write passing pre-commit hook");
        set_executable_permissions(&pre_hook).expect("chmod passing pre-commit");

        let snap_before_retry = handle.latest_snapshot();
        let commit_outcome = commit(
            &handle,
            CommitRequest {
                repo_id: snap_before_retry.repo_id.clone(),
                subject: user_manual_subject.to_string(),
                body: user_manual_body.to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-10i-e2e-commit-ok".to_string(),
                expected_state_version: snap_before_retry.state_version,
                expected_index_version: snap_before_retry.index_version,
            },
            None,
            None,
        )
        .await
        .expect("re-commit with preserved manual draft must succeed");

        // 6. 重读真实 Git HEAD 校验提交 OID 与完整提交消息（且工作区未暂存 v3 保持完好）
        let real_head_oid =
            String::from_utf8_lossy(&run_git_ok(&repo, &["rev-parse", "HEAD"]).stdout)
                .trim()
                .to_string();
        assert_eq!(real_head_oid, commit_outcome.commit_oid);
        assert_eq!(
            commit_outcome.snapshot.head_oid.as_deref(),
            Some(real_head_oid.as_str())
        );
        let real_commit_msg =
            String::from_utf8_lossy(&run_git_ok(&repo, &["log", "-1", "--format=%B"]).stdout)
                .into_owned();
        assert!(real_commit_msg.contains(user_manual_subject));
        assert!(real_commit_msg.contains(user_manual_body));
        assert_eq!(
            fs::read_to_string(repo.path().join("src/flow.rs")).expect("read worktree v3"),
            "pub const VERSION: u32 = 3;\n"
        );

        assert!(guard.close_async().await);

        // 7. 冲突状态机真实退出链路验证（Continue / Skip / Abort）
        let conflict_mgr = RepoManager::new(EnvFixState::new());

        // 7a. Rebase 冲突解决并暂存后执行 Continue 成功收口
        let rebase_continue_repo = FixtureRepo::rebase_conflict(2026_1911);
        let (rc_handle, rc_snap) = conflict_mgr
            .open_repo_handle(rebase_continue_repo.path(), None)
            .await
            .expect("open rebase continue repo");
        assert_eq!(rc_snap.operation_kind, RepoOperationKind::Rebasing);
        assert!(rc_snap.conflict_count > 0);
        rebase_continue_repo
            .try_write_repo_file("conflict.txt", b"resolved rebase content\n")
            .expect("resolve conflict.txt");
        let rc_staged = stage_paths(
            &rc_handle,
            StagePathsRequest {
                repo_id: rc_snap.repo_id.clone(),
                paths: vec!["conflict.txt".to_string()],
                operation_id: "op-10i-e2e-resolve-stage".to_string(),
                expected_state_version: rc_snap.state_version,
                expected_index_version: rc_snap.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved conflict.txt");
        assert!(rc_staged.allowed_actions.can_continue_operation);
        let rc_done = execute_operation_exit(
            &rc_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-10i-e2e-rebase-continue")
                .with_expected_versions(
                    Some(rc_staged.state_version),
                    Some(rc_staged.index_version),
                ),
            None,
        )
        .await
        .expect("rebase continue after conflict resolution must succeed");
        assert_eq!(rc_done.operation_kind, RepoOperationKind::None);
        assert_eq!(rc_done.conflict_count, 0);

        // 7b. Rebase 冲突执行 Skip 成功跳过当前步收口
        let rebase_skip_repo = FixtureRepo::rebase_conflict(2026_1912);
        let (rs_handle, rs_snap) = conflict_mgr
            .open_repo_handle(rebase_skip_repo.path(), None)
            .await
            .expect("open rebase skip repo");
        assert!(rs_snap.allowed_actions.can_skip_operation);
        let rs_done = execute_operation_exit(
            &rs_handle,
            OperationExitRequest::new(OperationExitAction::Skip, "op-10i-e2e-rebase-skip")
                .with_expected_versions(Some(rs_snap.state_version), Some(rs_snap.index_version)),
            None,
        )
        .await
        .expect("rebase skip must succeed");
        assert_eq!(rs_done.operation_kind, RepoOperationKind::None);
        assert_eq!(rs_done.conflict_count, 0);

        // 7c. Merge 冲突执行 Abort 完整回退并收口
        let merge_abort_repo = FixtureRepo::merge_conflict(2026_1913);
        let (ma_handle, ma_snap) = conflict_mgr
            .open_repo_handle(merge_abort_repo.path(), None)
            .await
            .expect("open merge abort repo");
        assert_eq!(ma_snap.operation_kind, RepoOperationKind::Merging);
        assert!(!ma_snap.allowed_actions.can_skip_operation);
        assert!(ma_snap.allowed_actions.can_abort_operation);
        let ma_done = execute_operation_exit(
            &ma_handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-10i-e2e-merge-abort")
                .with_expected_versions(Some(ma_snap.state_version), Some(ma_snap.index_version)),
            None,
        )
        .await
        .expect("merge abort must succeed");
        assert_eq!(ma_done.operation_kind, RepoOperationKind::None);
        assert_eq!(ma_done.conflict_count, 0);
    });
}
