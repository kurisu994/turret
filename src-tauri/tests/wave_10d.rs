//! 波次 10D 端到端集成验收测试：
//! - 10D.1 文本/二进制 Unified Diff 引擎（三版本双基准与真实提交验证、忽略空白、二进制摘要与删除体积、三维阈值独立触发、多 Hunk 独立偏移与分片契约、超 128 KiB UTF-8 续片、快照范围校验与实时来源 StaleState、Filter/LFS 只读恢复，覆盖 a07 / a08）
//! - 10D.2 `repo_commit` IPC 接线端到端（正常提交、pre-commit Hook 拒绝、`--no-verify` 跳过与句柄清理，覆盖 a09）
//! - 10D.3 OpenAI 兼容 SSE 流式客户端端到端（Base URL 安全策略与远程 HTTP 拦截、真实仓库上下文→SSE 请求集成、UTF-8 跨字节与跨帧切片、Fence 剥离与多段正文、空闲超时、首帧前/流中取消、末帧原子竞态、跨分片密钥拦截、HTTP/SSE 完整性与事件边界、Rust→TS 真实共享回放契约，覆盖 a10 / a11 / a12 / Q10）

mod support;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::process::Output;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use support::fixtures::{FixtureHookKind, FixtureRepo};
use support::sse::{DisconnectReason, MockSseServer, SseScript};
use turret_lib::ai::client::{
    normalize_chat_completions_url, parse_commit_message, stream_commit_message,
    strip_outer_commit_fence, AiCancelHandle, AiClientConfig, AiGenerationResult,
    AiParsedCommitMessage, AiStreamIdentity, AiStreamSessionRegistry, SseIncrementalDecoder,
};
use turret_lib::ai::context::{
    build_ai_commit_context, AiCommitContext, AiContextFileSummary, AiContextOptions,
    AiFileChangeKind,
};
use turret_lib::ai::keychain::{
    KeychainBackend, KeychainBackendError, KeychainManager, SecretString, KEYCHAIN_SERVICE,
};
use turret_lib::env_fix::EnvFixState;
use turret_lib::git::cli_writer::commit as git_commit;
use turret_lib::git::reader::{read_file_diff, read_file_diff_with_env};
use turret_lib::ipc::{
    AiCommitMode, AppErrorCode, CommitRequest, DiffBasis, DiffChunkSlice, DiffKind, DiffLine,
    DiffLineKind, DiffRequest, DiffResponse, DiffTruncatedReason, IpcStreamFrame, RepoSnapshot,
    StagePathsRequest,
};
use turret_lib::repo_manager::RepoManager;
use turret_lib::thresholds::{
    count_line_chars, DIFF_CHUNK_MAX_BYTES, DIFF_CHUNK_MAX_LINES, MAX_DIFF_BYTES, MAX_DIFF_LINES,
    MAX_DIFF_LINE_CHARS,
};
use turret_lib::{commands, dispatch_ipc_smoke};

/// P1-22 共享 Rust→TS 真实流事件回放契约夹具（由本测试校验与真实 `stream_commit_message` 100% 一致，由 TS `10D.2.test.ts` 原样回放）
const AI_STREAM_REPLAY_FIXTURE: &str =
    include_str!("../../tests/fixtures/contracts/10d-ai-stream-replay.json");

/// 构造单线程 Tokio 运行时（项目 Cargo.toml 冻结，未启用 tokio macros 特性）
fn build_current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

/// 构造多线程 Tokio 运行时（用于并发取消与模拟 SSE 服务端交互场景）
fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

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

fn run_fixture_git_stdout(repo: &FixtureRepo, args: &[&str]) -> String {
    let output = run_fixture_git_ok(repo, args);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// 为临时测试仓库锁定本地提交配置，隔离宿主机全局 `commit.gpgsign` / `core.hooksPath` 干扰
fn isolate_local_commit_config(repo: &FixtureRepo) {
    run_fixture_git_ok(repo, &["config", "--local", "commit.gpgsign", "false"]);
    run_fixture_git_ok(repo, &["config", "--local", "core.hooksPath", ".git/hooks"]);
}

/// 进程级全局 `RepoManager` 清理守卫，防止测试中断导致句柄残留污染其他用例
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

/// 测试专用纯内存系统凭据后端（精确记录 `get_secret` 调用次数以验证按需读取策略）
struct InMemoryKeychainBackend {
    entries: Mutex<HashMap<(String, String), SecretString>>,
    get_calls: AtomicUsize,
}

impl InMemoryKeychainBackend {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            get_calls: AtomicUsize::new(0),
        }
    }

    fn seed(&self, account: &str, secret: &str) {
        let key = (KEYCHAIN_SERVICE.to_string(), account.to_ascii_lowercase());
        self.entries
            .lock()
            .expect("lock mock keychain entries")
            .insert(key, SecretString::new(secret));
    }

    fn get_calls(&self) -> usize {
        self.get_calls.load(Ordering::SeqCst)
    }
}

impl KeychainBackend for InMemoryKeychainBackend {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        let key = (service.to_string(), account.to_string());
        self.entries
            .lock()
            .expect("lock mock keychain entries")
            .insert(key, secret.clone());
        Ok(())
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        self.get_calls.fetch_add(1, Ordering::SeqCst);
        let key = (service.to_string(), account.to_string());
        self.entries
            .lock()
            .expect("lock mock keychain entries")
            .get(&key)
            .cloned()
            .ok_or(KeychainBackendError::NotFound)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        let key = (service.to_string(), account.to_string());
        match self
            .entries
            .lock()
            .expect("lock mock keychain entries")
            .remove(&key)
        {
            Some(_) => Ok(()),
            None => Err(KeychainBackendError::NotFound),
        }
    }
}

fn sse_delta_event(content: &str) -> String {
    let payload = json!({
        "id": "chatcmpl-wave-10d",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "content": content },
            "finish_reason": Value::Null
        }]
    });
    format!("data: {payload}\n\n")
}

fn sse_done_event() -> &'static str {
    "data: [DONE]\n\n"
}

fn sample_ai_commit_context() -> AiCommitContext {
    let diff_body = concat!(
        "diff --git a/src/lib.rs b/src/lib.rs\n",
        "@@ -1,2 +1,4 @@\n",
        " pub fn version() -> u32 {\n",
        "-    1\n",
        "+    // 支持流式提交消息生成\n",
        "+    2\n",
        " }\n"
    )
    .to_string();
    let prompt_text = format!(
        "## Commit Scope\nMode: normal\nBase: HEAD\n\n## Changed Files (1)\n- M src/lib.rs (+2/-1)\n\n## Diff\n{diff_body}"
    );
    let total_chars = prompt_text.chars().count();
    AiCommitContext {
        commit_mode: AiCommitMode::Normal,
        base_ref_label: "HEAD".to_string(),
        base_oid: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
        snapshot_id: "fixed-snap-wave-10d".to_string(),
        index_version: 3,
        files: vec![AiContextFileSummary {
            repo_path: "src/lib.rs".to_string(),
            kind: AiFileChangeKind::Modified,
            additions: Some(2),
            deletions: Some(1),
            is_binary: false,
            old_path: None,
            similarity: None,
        }],
        recent_commit_titles: vec!["feat: baseline commit".to_string()],
        stat_summary: " src/lib.rs | 3 ++-\n 1 file changed, 2 insertions(+), 1 deletion(-)"
            .to_string(),
        diff_body,
        total_chars,
        truncated: false,
        prompt_text,
    }
}

fn make_ai_config(base_url: String, idle_timeout_ms: u64, account: &str) -> AiClientConfig {
    AiClientConfig {
        base_url,
        model: "gpt-4o-mini".to_string(),
        system_prompt: "Generate a concise Conventional Commit message.".to_string(),
        connect_timeout_ms: 2_000,
        idle_timeout_ms,
        keychain_account: account.to_string(),
        allow_insecure_remote_http: false,
    }
}

fn make_ai_identity(request_id: &str, operation_id: &str) -> AiStreamIdentity {
    AiStreamIdentity {
        request_id: request_id.to_string(),
        operation_id: operation_id.to_string(),
        repo_id: "repo-wave-10d".to_string(),
        index_version: 3,
        draft_revision: 1,
    }
}

fn is_client_disconnect(reason: &DisconnectReason) -> bool {
    matches!(
        reason,
        DisconnectReason::ClientClosed | DisconnectReason::ClientReset
    )
}

/// P2-09：严格断言 `MockSseServer` 明确观测到客户端主动断连（拒绝把 `Timeout` 当作正常断连）
fn assert_mock_server_client_disconnected(
    server: &MockSseServer,
    conn_index: usize,
    scenario: &str,
) {
    let reason = server
        .wait_for_disconnect(conn_index, Duration::from_secs(3))
        .unwrap_or_else(|| {
            panic!("MockSseServer did not observe disconnect within 3s for {scenario}")
        });
    assert!(
        is_client_disconnect(&reason),
        "expected explicit ClientClosed/ClientReset for {scenario} (Timeout is forbidden), got {reason:?}"
    );
}

/// 校验 Rust→TS 流事件序列的 JSON 线格式回放契约（camelCase 字段、递增 seq、唯一终态、合法顺序、终态后零残帧）
fn assert_stream_frames_wire_contract(
    frames: &[IpcStreamFrame],
    expected_request_id: &str,
    expected_operation_id: &str,
    expected_terminal_kind: &str,
) -> Vec<Value> {
    assert!(
        !frames.is_empty(),
        "stream frames must contain at least the terminal frame"
    );

    let json_text = serde_json::to_string(frames).expect("serialize IpcStreamFrame list to JSON");
    let roundtrip: Vec<IpcStreamFrame> =
        serde_json::from_str(&json_text).expect("roundtrip IpcStreamFrame list from JSON");
    assert_eq!(roundtrip, frames);

    let parsed: Value = serde_json::from_str(&json_text).expect("parse serialized frames JSON");
    let items = parsed
        .as_array()
        .expect("serialized stream frames must be a JSON array");
    assert_eq!(items.len(), frames.len());

    let mut prev_seq = 0u64;
    let mut terminal_count = 0usize;
    let mut terminal_seen = false;

    for (idx, item) in items.iter().enumerate() {
        let obj = item
            .as_object()
            .expect("each serialized IpcStreamFrame must be a JSON object");

        // 严禁出现 snake_case 键名漂移
        assert!(
            !obj.contains_key("request_id"),
            "unexpected snake_case request_id in frame #{idx}: {item}"
        );
        assert!(
            !obj.contains_key("operation_id"),
            "unexpected snake_case operation_id in frame #{idx}: {item}"
        );
        assert!(
            !obj.contains_key("state_version"),
            "unexpected snake_case state_version in frame #{idx}: {item}"
        );

        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .expect("frame must have string kind");
        let req_id = obj
            .get("requestId")
            .and_then(Value::as_str)
            .expect("frame must have camelCase requestId");
        let op_id = obj
            .get("operationId")
            .and_then(Value::as_str)
            .expect("frame must have camelCase operationId");
        let seq = obj
            .get("seq")
            .and_then(Value::as_u64)
            .expect("frame must have u64 seq");

        assert_eq!(req_id, expected_request_id);
        assert_eq!(op_id, expected_operation_id);
        assert!(
            seq > prev_seq,
            "frame seq must strictly increase: prev={prev_seq}, cur={seq}"
        );
        prev_seq = seq;

        assert!(
            !terminal_seen,
            "no extra frame may appear after terminal frame (frame #{idx}: {item})"
        );

        match kind {
            "delta" => {
                assert!(
                    obj.get("chunk").and_then(Value::as_str).is_some(),
                    "delta frame must carry string chunk: {item}"
                );
            }
            "completed" => {
                assert!(
                    obj.get("stateVersion").and_then(Value::as_u64).is_some(),
                    "completed frame must carry camelCase stateVersion: {item}"
                );
                terminal_seen = true;
                terminal_count += 1;
            }
            "failed" => {
                let err_obj = obj
                    .get("error")
                    .and_then(Value::as_object)
                    .expect("failed frame must carry error object");
                assert!(err_obj.get("code").and_then(Value::as_str).is_some());
                assert!(err_obj.get("message").and_then(Value::as_str).is_some());
                assert!(err_obj.get("retryable").and_then(Value::as_bool).is_some());
                terminal_seen = true;
                terminal_count += 1;
            }
            "cancelled" => {
                terminal_seen = true;
                terminal_count += 1;
            }
            other => panic!("unexpected stream frame kind '{other}' in frame #{idx}: {item}"),
        }
    }

    assert_eq!(
        terminal_count, 1,
        "stream must emit strictly one terminal frame"
    );
    let last_kind = items
        .last()
        .and_then(|v| v.get("kind"))
        .and_then(Value::as_str)
        .expect("last frame must have kind");
    assert_eq!(last_kind, expected_terminal_kind);

    items.clone()
}

/// P1-07：按序无损重组超 128 KiB 单行产生的连续 UTF-8 行内续片（共享相同 `(kind, hunk_id, old_line_number, new_line_number)`）
fn merge_continuation_diff_lines(raw_lines: Vec<DiffLine>) -> Vec<DiffLine> {
    let mut logical: Vec<DiffLine> = Vec::with_capacity(raw_lines.len());
    for line in raw_lines {
        let is_continuation = logical.last().is_some_and(|prev| {
            line.kind != DiffLineKind::NoNewline
                && prev.kind == line.kind
                && prev.hunk_id == line.hunk_id
                && prev.old_line_number == line.old_line_number
                && prev.new_line_number == line.new_line_number
        });
        if is_continuation {
            if let Some(prev) = logical.last_mut() {
                prev.content.push_str(&line.content);
            }
        } else {
            logical.push(line);
        }
    }
    logical
}

/// 拉取首包摘要后逐片请求 `summary.chunks` 中全部 `(hunk_index, chunk_index)` 并无损拼接所有逻辑 `DiffLine`：
/// - P2-02：按 Hunk 独立校验 `offset_lines` / `offset_bytes`（每个 Hunk 各自从 0 起算），并逐片核对 `source_fingerprint`；
/// - P1-06：校验每次单片响应的 `chunks` 目录仅包含目标 Hunk 的目录项；
/// - P1-07：校验每个分片严格满足 `byte_size <= DIFF_CHUNK_MAX_BYTES` 与 `line_count <= DIFF_CHUNK_MAX_LINES`，并按序重组续片。
async fn fetch_and_splice_all_chunks(
    handle: &turret_lib::repo_manager::RepoHandle,
    snap: &RepoSnapshot,
    repo_path: &str,
    basis: DiffBasis,
    summary: &DiffResponse,
) -> Vec<DiffLine> {
    assert!(
        !summary.chunks.is_empty(),
        "chunked summary for {repo_path} must provide non-empty chunks directory"
    );

    let mut raw_spliced = Vec::with_capacity(summary.total_lines);
    let mut total_spliced_bytes = 0usize;
    let mut per_hunk_offsets: HashMap<u32, (usize, usize)> = HashMap::new();

    for slice in &summary.chunks {
        assert!(
            slice.byte_size <= DIFF_CHUNK_MAX_BYTES,
            "chunk slice byte_size {} exceeded DIFF_CHUNK_MAX_BYTES ({DIFF_CHUNK_MAX_BYTES}) for {repo_path}",
            slice.byte_size
        );
        assert!(
            slice.line_count <= DIFF_CHUNK_MAX_LINES,
            "chunk slice line_count {} exceeded DIFF_CHUNK_MAX_LINES ({DIFF_CHUNK_MAX_LINES}) for {repo_path}",
            slice.line_count
        );

        let (expected_offset_lines, expected_offset_bytes) =
            per_hunk_offsets.entry(slice.hunk_index).or_insert((0, 0));
        assert_eq!(
            slice.offset_lines, *expected_offset_lines,
            "chunk slice offset_lines must be contiguous within hunk {} for {repo_path}",
            slice.hunk_index
        );
        assert_eq!(
            slice.offset_bytes, *expected_offset_bytes,
            "chunk slice offset_bytes must be contiguous within hunk {} for {repo_path}",
            slice.hunk_index
        );

        let chunk_res = read_file_diff(
            handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: repo_path.to_string(),
                basis,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some(format!(
                    "req-chunk-{}-h{}-c{}",
                    repo_path, slice.hunk_index, slice.chunk_index
                )),
                hunk_index: Some(slice.hunk_index),
                chunk_index: Some(slice.chunk_index),
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("fetching valid chunk slice must succeed");

        // P2-02：逐片核对来源指纹一致
        assert_eq!(
            chunk_res.source_fingerprint, summary.source_fingerprint,
            "chunk source_fingerprint drifted from summary for {repo_path}"
        );
        assert_eq!(chunk_res.chunk_index, slice.chunk_index);
        assert_eq!(chunk_res.total_chunks, slice.total_chunks);
        assert_eq!(chunk_res.offset_lines, slice.offset_lines);
        assert_eq!(chunk_res.offset_bytes, slice.offset_bytes);
        assert_eq!(
            chunk_res.lines.len(),
            slice.line_count,
            "returned lines length must equal chunk slice line_count"
        );
        assert!(!chunk_res.lines.is_empty());

        // P1-06：单片响应的 chunks 目录必须仅含目标 Hunk 的目录项
        assert!(
            !chunk_res.chunks.is_empty(),
            "single-chunk response for {repo_path} must include target hunk directory"
        );
        assert!(
            chunk_res
                .chunks
                .iter()
                .all(|c| c.hunk_index == slice.hunk_index && c.hunk_id == slice.hunk_id),
            "single-chunk response chunks must only contain target hunk {} for {repo_path}, got {:?}",
            slice.hunk_index,
            chunk_res.chunks
        );

        let mut actual_chunk_bytes = 0usize;
        for line in &chunk_res.lines {
            assert_eq!(line.hunk_id, slice.hunk_id);
            actual_chunk_bytes = actual_chunk_bytes.saturating_add(line.content.len());
        }
        assert_eq!(
            actual_chunk_bytes, slice.byte_size,
            "actual chunk bytes must equal slice.byte_size for {repo_path}"
        );
        assert!(
            actual_chunk_bytes <= DIFF_CHUNK_MAX_BYTES,
            "actual chunk bytes {actual_chunk_bytes} exceeded DIFF_CHUNK_MAX_BYTES for {repo_path}"
        );

        *expected_offset_lines += chunk_res.lines.len();
        *expected_offset_bytes += actual_chunk_bytes;
        total_spliced_bytes += actual_chunk_bytes;
        raw_spliced.extend(chunk_res.lines);
    }

    assert_eq!(
        total_spliced_bytes, summary.total_bytes,
        "spliced byte total must exactly equal summary.total_bytes for {repo_path}"
    );
    let logical = merge_continuation_diff_lines(raw_spliced);
    assert_eq!(
        logical.len(),
        summary.total_lines,
        "spliced logical line count must exactly equal summary.total_lines for {repo_path}"
    );
    logical
}

#[test]
fn wave_10d1_a07_a08_diff_three_versions_whitespace_binary_and_stale_state() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());

        let repo = FixtureRepo::normal_repo(10_401);
        isolate_local_commit_config(&repo);

        // 1. 准备同路径三版本（HEAD=A、Index=B、Worktree=C）、纯空白变更文件与二进制文件
        repo.try_write_repo_file("three_versions.txt", b"line 1\nversion_A_head\nline 3\n")
            .expect("write version A");
        repo.try_write_repo_file("whitespace.txt", b"fn demo() {\n    let x = 1;\n}\n")
            .expect("write whitespace baseline");
        let bin_v1: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x01, 0x02, 0x03, 0xff, 0xfe];
        repo.try_write_repo_file("assets/sample.bin", bin_v1)
            .expect("write binary v1");
        run_fixture_git_ok(
            &repo,
            &[
                "add",
                "three_versions.txt",
                "whitespace.txt",
                "assets/sample.bin",
            ],
        );
        run_fixture_git_ok(&repo, &["commit", "-m", "chore: seed 10D.1 diff fixtures"]);

        // 写入 Index=B 并暂存，再写入 Worktree=C（未暂存）
        repo.try_write_repo_file("three_versions.txt", b"line 1\nversion_B_index\nline 3\n")
            .expect("write version B");
        run_fixture_git_ok(&repo, &["add", "three_versions.txt"]);
        let worktree_c_bytes = b"line 1\nversion_C_worktree\nline 3\n";
        repo.try_write_repo_file("three_versions.txt", worktree_c_bytes)
            .expect("write version C");

        // 纯空白修改（仅行内缩进与空格变化）
        repo.try_write_repo_file(
            "whitespace.txt",
            b"fn demo() {\n        let   x =   1;   \n}\n",
        )
        .expect("write whitespace-only edit");

        // 修改二进制文件并暂存
        let bin_v2: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x00, 0xaa, 0xbb, 0xcc, 0xdd, 0x00, 0x11, 0x22,
        ];
        repo.try_write_repo_file("assets/sample.bin", bin_v2)
            .expect("write binary v2");
        run_fixture_git_ok(&repo, &["add", "assets/sample.bin"]);

        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open 10D.1 diff repo");

        // 记录读取前的 Index 与 Worktree 原始字节，确保纯只读零副作用
        let index_bytes_before =
            fs::read(handle.git_dir().join("index")).expect("read index before diff");
        let worktree_bytes_before =
            fs::read(repo.path().join("three_versions.txt")).expect("read worktree before diff");
        assert_eq!(worktree_bytes_before, worktree_c_bytes);

        // 2. Staged 仅体现 A -> B
        let staged_diff = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "three_versions.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-staged".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("read_file_diff Staged should succeed");

        assert_eq!(staged_diff.repo_id, snap.repo_id);
        assert_eq!(staged_diff.repo_path, "three_versions.txt");
        assert_eq!(staged_diff.basis, DiffBasis::Staged);
        assert_eq!(staged_diff.kind, DiffKind::Text);
        assert!(!staged_diff.summary_only);
        assert!(staged_diff.truncated_reasons.is_empty());
        assert!(!staged_diff.source_fingerprint.is_empty());
        assert!(staged_diff.lines.iter().any(|line| {
            line.kind == DiffLineKind::Deletion
                && line.content == "version_A_head"
                && line.old_line_number == Some(2)
                && line.new_line_number.is_none()
        }));
        assert!(staged_diff.lines.iter().any(|line| {
            line.kind == DiffLineKind::Addition
                && line.content == "version_B_index"
                && line.old_line_number.is_none()
                && line.new_line_number == Some(2)
        }));
        assert!(
            staged_diff
                .lines
                .iter()
                .all(|line| !line.content.contains("version_C_worktree")),
            "Staged diff must not leak worktree version C"
        );

        // 3. Unstaged 仅体现 B -> C（同时覆盖 read_file_diff_with_env 导出入口）
        let unstaged_diff = read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "three_versions.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-unstaged".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &env_state,
        )
        .await
        .expect("read_file_diff_with_env Unstaged should succeed");

        assert_eq!(unstaged_diff.basis, DiffBasis::Unstaged);
        assert_eq!(unstaged_diff.kind, DiffKind::Text);
        assert!(!unstaged_diff.summary_only);
        assert_ne!(
            unstaged_diff.source_fingerprint,
            staged_diff.source_fingerprint
        );
        assert!(unstaged_diff.lines.iter().any(|line| {
            line.kind == DiffLineKind::Deletion
                && line.content == "version_B_index"
                && line.old_line_number == Some(2)
                && line.new_line_number.is_none()
        }));
        assert!(unstaged_diff.lines.iter().any(|line| {
            line.kind == DiffLineKind::Addition
                && line.content == "version_C_worktree"
                && line.old_line_number.is_none()
                && line.new_line_number == Some(2)
        }));
        assert!(
            unstaged_diff
                .lines
                .iter()
                .all(|line| !line.content.contains("version_A_head")),
            "Unstaged diff must not show HEAD version A"
        );

        // 读取前后 Index 与 Worktree 字节 100% 保持原样（纯只读）
        assert_eq!(
            fs::read(handle.git_dir().join("index")).expect("read index after diff"),
            index_bytes_before
        );
        assert_eq!(
            fs::read(repo.path().join("three_versions.txt")).expect("read worktree after diff"),
            worktree_bytes_before
        );

        // 4. 忽略空白切换：false 有差异，true 忽略纯空白变更
        let ws_sensitive = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "whitespace.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-ws-off".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("whitespace-sensitive diff should succeed");
        assert!(!ws_sensitive.ignore_whitespace);
        assert!(!ws_sensitive.lines.is_empty());
        assert!(ws_sensitive
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Addition));

        let ws_ignored = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "whitespace.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: true,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-ws-on".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("whitespace-ignored diff should succeed");
        assert!(ws_ignored.ignore_whitespace);
        assert!(
            ws_ignored.lines.is_empty(),
            "ignore_whitespace=true must ignore pure whitespace edits"
        );
        assert_eq!(ws_ignored.total_lines, 0);
        assert_ne!(
            ws_ignored.source_fingerprint,
            ws_sensitive.source_fingerprint
        );

        // 5. 二进制文件摘要
        let binary_diff = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "assets/sample.bin".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-binary".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("binary file diff should succeed");
        assert_eq!(binary_diff.kind, DiffKind::Binary);
        assert!(binary_diff.summary_only);
        assert!(binary_diff.lines.is_empty());
        assert!(binary_diff.chunks.is_empty());
        assert_eq!(binary_diff.hunk_count, 0);
        assert_eq!(binary_diff.total_chunks, 0);
        assert!(
            binary_diff
                .content_text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            "binary diff must provide readable non-empty content_text"
        );

        // 6. 过期 state_version 与过期 index_version 拒绝并返回最新版本号
        // 先触发一次外部修改并刷新，使 state_version / index_version 推进，验证明确落后版本被拒
        repo.try_write_repo_file("bump_index.txt", b"bump version\n")
            .expect("write bump_index.txt");
        run_fixture_git_ok(&repo, &["add", "bump_index.txt"]);
        let latest_snap = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh snapshot after index bump");
        assert!(latest_snap.state_version > snap.state_version);
        assert!(latest_snap.index_version > snap.index_version);

        let stale_state_err = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: latest_snap.repo_id.clone(),
                repo_path: "three_versions.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: latest_snap.index_version,
                request_id: Some("req-10d1-stale-state".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect_err("stale state_version must be rejected");
        assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_state_err.latest_state_version,
            Some(latest_snap.state_version)
        );
        assert_eq!(
            stale_state_err.latest_index_version,
            Some(latest_snap.index_version)
        );

        let stale_index_err = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: latest_snap.repo_id.clone(),
                repo_path: "three_versions.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: latest_snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-stale-index".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect_err("stale index_version must be rejected");
        assert_eq!(stale_index_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_index_err.latest_state_version,
            Some(latest_snap.state_version)
        );
        assert_eq!(
            stale_index_err.latest_index_version,
            Some(latest_snap.index_version)
        );

        // 7. 11A.2 接入 Commit 基准后，缺少 commit_oid 的请求按契约返回 InvalidInput
        let commit_basis_err = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: latest_snap.repo_id.clone(),
                repo_path: "three_versions.txt".to_string(),
                basis: DiffBasis::Commit,
                ignore_whitespace: false,
                state_version: latest_snap.state_version,
                index_version: latest_snap.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect_err("DiffBasis::Commit without commit_oid must return InvalidInput after 11A.2");
        assert_eq!(commit_basis_err.code, AppErrorCode::InvalidInput);

        // 8. P2-02（a07 真实提交树真值验证）：提交当前已暂存的 Index=B，核验提交后 HEAD == B、Working Tree == C
        let commit_outcome = git_commit(
            &handle,
            CommitRequest {
                repo_id: latest_snap.repo_id.clone(),
                subject: "feat(a07): commit staged version B while keeping worktree C".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-10d1-a07-real-commit".to_string(),
                expected_state_version: latest_snap.state_version,
                expected_index_version: latest_snap.index_version,
            },
            None,
            None,
        )
        .await
        .expect("a07 real commit of staged B must succeed");
        let committed_snap = commit_outcome.snapshot;

        let head_blob = run_fixture_git_stdout(&repo, &["show", "HEAD:three_versions.txt"])
            .replace("\r\n", "\n");
        assert_eq!(
            head_blob, "line 1\nversion_B_index\nline 3\n",
            "HEAD tree after real commit must contain staged version B"
        );
        let worktree_after_commit =
            fs::read(repo.path().join("three_versions.txt")).expect("read worktree after commit");
        assert_eq!(
            worktree_after_commit, worktree_c_bytes,
            "Working Tree after real commit must preserve unstaged version C"
        );

        let post_commit_staged = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: committed_snap.repo_id.clone(),
                repo_path: "three_versions.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: committed_snap.state_version,
                index_version: committed_snap.index_version,
                request_id: Some("req-10d1-post-commit-staged".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("Staged diff after commit should succeed with empty diff");
        assert!(post_commit_staged.lines.is_empty());
        assert_eq!(post_commit_staged.total_lines, 0);

        let post_commit_unstaged = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: committed_snap.repo_id.clone(),
                repo_path: "three_versions.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: committed_snap.state_version,
                index_version: committed_snap.index_version,
                request_id: Some("req-10d1-post-commit-unstaged".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("Unstaged diff after commit must still compare B -> C");
        assert!(post_commit_unstaged.lines.iter().any(|line| {
            line.kind == DiffLineKind::Deletion && line.content == "version_B_index"
        }));
        assert!(post_commit_unstaged.lines.iter().any(|line| {
            line.kind == DiffLineKind::Addition && line.content == "version_C_worktree"
        }));
        assert!(post_commit_unstaged
            .lines
            .iter()
            .all(|line| !line.content.contains("version_A_head")));
    });
}

#[test]
fn wave_10d1_a08_diff_three_thresholds_and_chunk_splicing_integrity() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        let repo = FixtureRepo::normal_repo(10_402);
        isolate_local_commit_config(&repo);

        // 为单行超长字符测试先提交基线版本，使该样本走 Unstaged 修改路径
        repo.try_write_repo_file("over_line_chars.txt", b"old_short_line\n")
            .expect("write over_line_chars baseline");
        run_fixture_git_ok(&repo, &["add", "over_line_chars.txt"]);
        run_fixture_git_ok(&repo, &["commit", "-m", "chore: seed long-line baseline"]);

        // 样本 1：仅超 MAX_DIFF_LINES（3050 行，单行 5 字节，总字节约 15 KiB << 512 KiB）
        let line_count = MAX_DIFF_LINES + 50;
        let expected_over_lines: Vec<String> =
            (1..=line_count).map(|idx| format!("L{idx:04}")).collect();
        let over_lines_payload = format!("{}\n", expected_over_lines.join("\n"));
        assert!(over_lines_payload.len() < MAX_DIFF_BYTES);
        repo.try_write_repo_file("over_lines.txt", over_lines_payload.as_bytes())
            .expect("write over_lines.txt");

        // 样本 2：仅超 MAX_DIFF_BYTES（600 行 × 1000 字节 = 600,000 字节 > 512 KiB，行数与单行字符均不超限）
        let bytes_line_count = 600usize;
        assert!(bytes_line_count <= MAX_DIFF_LINES);
        let pad_994 = "x".repeat(994);
        let expected_over_bytes: Vec<String> = (1..=bytes_line_count)
            .map(|idx| format!("B{idx:04}_{pad_994}"))
            .collect();
        assert_eq!(count_line_chars(&expected_over_bytes[0]), 1_000);
        const { assert!(1_000 <= MAX_DIFF_LINE_CHARS) };
        let over_bytes_payload = format!("{}\n", expected_over_bytes.join("\n"));
        assert!(over_bytes_payload.len() > MAX_DIFF_BYTES);
        repo.try_write_repo_file("over_bytes.txt", over_bytes_payload.as_bytes())
            .expect("write over_bytes.txt");

        run_fixture_git_ok(&repo, &["add", "over_lines.txt", "over_bytes.txt"]);

        // 样本 3：仅超 MAX_DIFF_LINE_CHARS（含 4 字节 Unicode 字符，单行 2050 个标量字符 > 2000，总行数与总字节均远低于阈值）
        let long_scalar_line = format!("C0002_🚀_{}", "a".repeat(MAX_DIFF_LINE_CHARS + 42));
        let expected_long_chars = count_line_chars(&long_scalar_line);
        assert_eq!(expected_long_chars, MAX_DIFF_LINE_CHARS + 50);
        let expected_over_chars_new = [
            "C0001_header".to_string(),
            long_scalar_line,
            "C0003_footer".to_string(),
        ];
        let over_chars_payload = format!("{}\n", expected_over_chars_new.join("\n"));
        assert!(over_chars_payload.len() < MAX_DIFF_BYTES);
        repo.try_write_repo_file("over_line_chars.txt", over_chars_payload.as_bytes())
            .expect("write modified over_line_chars.txt");

        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open 10D.1 threshold repo");

        // ==================== 验证 1：仅超 MAX_DIFF_LINES + 全分片拼接 + 越界校验 ====================
        let lines_summary = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "over_lines.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-over-lines-summary".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("read over_lines summary");

        assert_eq!(lines_summary.kind, DiffKind::Text);
        assert!(lines_summary.summary_only);
        assert!(lines_summary.lines.is_empty());
        assert_eq!(
            lines_summary.truncated_reasons,
            vec![DiffTruncatedReason::MaxLines]
        );
        assert_eq!(lines_summary.total_lines, line_count);
        assert!(lines_summary.chunks.len() >= line_count.div_ceil(DIFF_CHUNK_MAX_LINES));

        let spliced_lines = fetch_and_splice_all_chunks(
            &handle,
            &snap,
            "over_lines.txt",
            DiffBasis::Staged,
            &lines_summary,
        )
        .await;
        assert_eq!(spliced_lines.len(), expected_over_lines.len());
        for (idx, (actual, expected_text)) in spliced_lines
            .iter()
            .zip(expected_over_lines.iter())
            .enumerate()
        {
            assert_eq!(actual.kind, DiffLineKind::Addition);
            assert_eq!(actual.old_line_number, None);
            assert_eq!(actual.new_line_number, Some((idx + 1) as u32));
            assert_eq!(&actual.content, expected_text);
        }

        // 越界 hunk_index 与越界 chunk_index 均返回 InvalidInput
        let oob_hunk_err = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "over_lines.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-oob-hunk".to_string()),
                hunk_index: Some(lines_summary.hunk_count + 5),
                chunk_index: Some(0),
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect_err("out-of-bounds hunk_index must return InvalidInput");
        assert_eq!(oob_hunk_err.code, AppErrorCode::InvalidInput);

        let oob_chunk_err = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "over_lines.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-oob-chunk".to_string()),
                hunk_index: Some(0),
                chunk_index: Some(lines_summary.total_chunks + 5),
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect_err("out-of-bounds chunk_index must return InvalidInput");
        assert_eq!(oob_chunk_err.code, AppErrorCode::InvalidInput);

        // ==================== 验证 2：仅超 MAX_DIFF_BYTES + 全分片拼接 ====================
        let bytes_summary = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "over_bytes.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-over-bytes-summary".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("read over_bytes summary");

        assert_eq!(bytes_summary.kind, DiffKind::Text);
        assert!(bytes_summary.summary_only);
        assert!(bytes_summary.lines.is_empty());
        assert_eq!(
            bytes_summary.truncated_reasons,
            vec![DiffTruncatedReason::MaxBytes]
        );
        assert_eq!(bytes_summary.total_lines, bytes_line_count);
        assert!(bytes_summary.total_bytes > MAX_DIFF_BYTES);
        assert!(
            bytes_summary.chunks.len() >= (bytes_line_count * 1_000).div_ceil(DIFF_CHUNK_MAX_BYTES)
        );

        let spliced_bytes = fetch_and_splice_all_chunks(
            &handle,
            &snap,
            "over_bytes.txt",
            DiffBasis::Staged,
            &bytes_summary,
        )
        .await;
        assert_eq!(spliced_bytes.len(), expected_over_bytes.len());
        for (idx, (actual, expected_text)) in spliced_bytes
            .iter()
            .zip(expected_over_bytes.iter())
            .enumerate()
        {
            assert_eq!(actual.kind, DiffLineKind::Addition);
            assert_eq!(actual.old_line_number, None);
            assert_eq!(actual.new_line_number, Some((idx + 1) as u32));
            assert_eq!(&actual.content, expected_text);
        }

        // ==================== 验证 3：仅超 MAX_DIFF_LINE_CHARS（Unstaged）+ 全分片拼接 ====================
        let chars_summary = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "over_line_chars.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-10d1-over-chars-summary".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("read over_line_chars summary");

        assert_eq!(chars_summary.kind, DiffKind::Text);
        assert!(chars_summary.summary_only);
        assert!(chars_summary.lines.is_empty());
        assert_eq!(
            chars_summary.truncated_reasons,
            vec![DiffTruncatedReason::MaxLineChars]
        );
        assert_eq!(chars_summary.max_line_chars, expected_long_chars);
        assert_eq!(chars_summary.total_lines, 4);

        let spliced_chars = fetch_and_splice_all_chunks(
            &handle,
            &snap,
            "over_line_chars.txt",
            DiffBasis::Unstaged,
            &chars_summary,
        )
        .await;
        assert_eq!(spliced_chars.len(), 4);
        assert_eq!(spliced_chars[0].kind, DiffLineKind::Deletion);
        assert_eq!(spliced_chars[0].old_line_number, Some(1));
        assert_eq!(spliced_chars[0].new_line_number, None);
        assert_eq!(spliced_chars[0].content, "old_short_line");
        for (offset, expected_text) in expected_over_chars_new.iter().enumerate() {
            let line = &spliced_chars[offset + 1];
            assert_eq!(line.kind, DiffLineKind::Addition);
            assert_eq!(line.old_line_number, None);
            assert_eq!(line.new_line_number, Some((offset + 1) as u32));
            assert_eq!(&line.content, expected_text);
        }
    });
}

#[test]
fn wave_10d2_a09_repo_commit_ipc_wiring_hooks_and_no_verify() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        // ==================== 1. 常规暂存后通过 dispatch_ipc_smoke("repo_commit", ...) 提交 ====================
        let repo = FixtureRepo::normal_repo(10_420);
        isolate_local_commit_config(&repo);
        repo.try_write_repo_file("ipc_commit_target.txt", b"committed via 10D.2 repo_commit\n")
            .expect("write ipc_commit_target.txt");

        let open_val = dispatch_ipc_smoke(
            "repo_open",
            json!({ "path": repo.path().to_string_lossy() }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_open should succeed");
        let open_snap: RepoSnapshot =
            serde_json::from_value(open_val).expect("decode repo_open snapshot");
        let guard = SharedRepoGuard::new(open_snap.repo_id.clone());
        let head_before = open_snap.head_oid.clone();

        let staged_val = dispatch_ipc_smoke(
            "repo_stage_paths",
            json!({
                "request": StagePathsRequest {
                    repo_id: open_snap.repo_id.clone(),
                    paths: vec!["ipc_commit_target.txt".to_string()],
                    operation_id: "op-10d2-stage".to_string(),
                    expected_state_version: open_snap.state_version,
                    expected_index_version: open_snap.index_version,
                }
            }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_stage_paths should succeed");
        let staged_snap: RepoSnapshot =
            serde_json::from_value(staged_val).expect("decode staged snapshot");
        assert!(staged_snap.allowed_actions.has_staged_changes);
        assert!(staged_snap.allowed_actions.can_commit);

        let commit_req = CommitRequest {
            repo_id: open_snap.repo_id.clone(),
            subject: "feat(ipc): wire repo_commit end-to-end".to_string(),
            body: "Verified via dispatch_ipc_smoke in wave 10D.2.".to_string(),
            amend: false,
            no_verify: false,
            operation_id: "op-10d2-commit-ok".to_string(),
            expected_state_version: staged_snap.state_version,
            expected_index_version: staged_snap.index_version,
        };
        let committed_val = dispatch_ipc_smoke(
            "repo_commit",
            json!({ "request": commit_req }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_commit should succeed");
        let committed_snap: RepoSnapshot =
            serde_json::from_value(committed_val).expect("decode committed snapshot");

        assert!(committed_snap.head_oid.is_some());
        assert_ne!(committed_snap.head_oid, head_before);
        assert!(committed_snap.state_version > staged_snap.state_version);
        assert!(!committed_snap.allowed_actions.has_staged_changes);

        let stored_msg = run_fixture_git_stdout(&repo, &["log", "-1", "--format=%B", "HEAD"])
            .replace("\r\n", "\n");
        assert_eq!(
            stored_msg.trim_end_matches('\n'),
            "feat(ipc): wire repo_commit end-to-end\n\nVerified via dispatch_ipc_smoke in wave 10D.2."
        );

        assert!(guard.close_async().await);
        assert!(RepoManager::shared().get_handle(&open_snap.repo_id).is_err());

        // ==================== 2. pre-commit Hook 拒绝 + no_verify: true 跳过并提交成功 ====================
        let hook_repo =
            FixtureRepo::with_hook(10_421, FixtureHookKind::PreCommitModifyIndexAndReject);
        isolate_local_commit_config(&hook_repo);

        let hook_open_val = dispatch_ipc_smoke(
            "repo_open",
            json!({ "path": hook_repo.path().to_string_lossy() }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_open hook repo should succeed");
        let hook_open_snap: RepoSnapshot =
            serde_json::from_value(hook_open_val).expect("decode hook repo snapshot");
        let hook_guard = SharedRepoGuard::new(hook_open_snap.repo_id.clone());
        let hook_head_before = hook_open_snap.head_oid.clone();

        let reject_req = CommitRequest {
            repo_id: hook_open_snap.repo_id.clone(),
            subject: "fix(hooks): rejected by pre-commit hook".to_string(),
            body: String::new(),
            amend: false,
            no_verify: false,
            operation_id: "op-10d2-hook-reject".to_string(),
            expected_state_version: hook_open_snap.state_version,
            expected_index_version: hook_open_snap.index_version,
        };
        let hook_err = dispatch_ipc_smoke("repo_commit", json!({ "request": reject_req }), None)
            .await
            .expect_err("pre-commit hook must reject repo_commit");
        assert_eq!(hook_err.code, AppErrorCode::HookFailed);

        let hook_stderr = hook_err
            .details
            .as_ref()
            .and_then(|d| d.get("stderr"))
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(
            hook_stderr.contains("pre-commit hook rejected")
                || hook_err.message.contains("pre-commit hook rejected"),
            "HookFailed must include stderr diagnostic, got message={:?}, details={:?}",
            hook_err.message,
            hook_err.details
        );

        // 确认 HEAD OID 未变，且最新版本号已同步推进
        let after_hook_val = dispatch_ipc_smoke(
            "repo_get_snapshot",
            json!({ "repoId": hook_open_snap.repo_id }),
            None,
        )
        .await
        .expect("repo_get_snapshot after hook failure should succeed");
        let after_hook_snap: RepoSnapshot =
            serde_json::from_value(after_hook_val).expect("decode post-hook snapshot");
        assert_eq!(after_hook_snap.head_oid, hook_head_before);
        let git_head_after_reject =
            run_fixture_git_stdout(&hook_repo, &["rev-parse", "HEAD"]).trim().to_string();
        assert_eq!(
            hook_head_before.as_deref(),
            Some(git_head_after_reject.as_str())
        );

        // 启用 no_verify: true 跳过 pre-commit Hook 并成功提交
        let bypass_req = CommitRequest {
            repo_id: hook_open_snap.repo_id.clone(),
            subject: "fix(hooks): bypass pre-commit with no_verify".to_string(),
            body: String::new(),
            amend: false,
            no_verify: true,
            operation_id: "op-10d2-hook-no-verify".to_string(),
            expected_state_version: after_hook_snap.state_version,
            expected_index_version: after_hook_snap.index_version,
        };
        let bypass_val = dispatch_ipc_smoke("repo_commit", json!({ "request": bypass_req }), None)
            .await
            .expect("repo_commit with no_verify=true must bypass pre-commit hook");
        let bypass_snap: RepoSnapshot =
            serde_json::from_value(bypass_val).expect("decode bypass commit snapshot");

        assert!(bypass_snap.head_oid.is_some());
        assert_ne!(bypass_snap.head_oid, hook_head_before);
        assert!(bypass_snap.state_version > after_hook_snap.state_version);

        assert!(hook_guard.close_async().await);
        assert!(RepoManager::shared()
            .get_handle(&hook_open_snap.repo_id)
            .is_err());
    });
}

#[test]
fn wave_10d3_a11_a12_ai_sse_urls_utf8_fences_and_wire_replay_contract() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        // ==================== 1. Base URL 归一全组合（单元断言 + 真实 HTTP 路径验证） ====================
        let url_cases = [
            (
                "http://127.0.0.1:8080",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1/",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1/chat/completions",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1/chat/completions/",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/openai",
                "https://proxy.example.com/openai/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/openai/",
                "https://proxy.example.com/openai/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/openai/v1/",
                "https://proxy.example.com/openai/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/openai/v1/chat/completions",
                "https://proxy.example.com/openai/v1/chat/completions",
            ),
        ];
        for (raw, expected) in url_cases {
            let normalized = normalize_chat_completions_url(raw)
                .unwrap_or_else(|err| panic!("URL {raw} should normalize cleanly: {err}"));
            assert_eq!(
                normalized, expected,
                "unexpected URL normalization for {raw}"
            );
        }

        for invalid in ["", "   ", "ftp://127.0.0.1:8080", "not-a-url", "http://"] {
            let err = normalize_chat_completions_url(invalid)
                .expect_err("invalid base URL must be rejected");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }

        // 启动本地 MockSseServer，验证 6 种 URL 变体实际请求路径
        let simple_sse = format!(
            "{}{}",
            sse_delta_event("chore: url probe"),
            sse_done_event()
        );
        let url_scripts: Vec<SseScript> = (0..6)
            .map(|_| SseScript::new().push_chunk_str(&simple_sse, Duration::ZERO))
            .collect();
        let url_server =
            MockSseServer::start_sequence(url_scripts).expect("start URL normalization SSE server");

        let backend = Arc::new(InMemoryKeychainBackend::new());
        let test_key = "sk-wave10d-url-test-1234567890";
        backend.seed("openai-url", test_key);
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );
        let context = sample_ai_commit_context();

        let base_variants = [
            (
                format!("http://{}", url_server.addr()),
                "/v1/chat/completions",
            ),
            (
                format!("http://{}/", url_server.addr()),
                "/v1/chat/completions",
            ),
            (
                format!("http://{}/v1", url_server.addr()),
                "/v1/chat/completions",
            ),
            (
                format!("http://{}/v1/", url_server.addr()),
                "/v1/chat/completions",
            ),
            (
                format!("http://{}/v1/chat/completions", url_server.addr()),
                "/v1/chat/completions",
            ),
            (
                format!("http://{}/proxy/", url_server.addr()),
                "/proxy/v1/chat/completions",
            ),
        ];

        for (idx, (base_url, _expected_path)) in base_variants.iter().enumerate() {
            keychain
                .seed_configured_account_with_endpoint("openai-url", base_url)
                .expect("bind URL variant endpoint");
            let config = make_ai_config(base_url.clone(), 2_000, "openai-url");
            let identity = make_ai_identity(&format!("req-url-{idx}"), &format!("op-url-{idx}"));
            let res = stream_commit_message(
                &config,
                &identity,
                &context,
                &keychain,
                AiCancelHandle::new(),
                10 + idx as u64,
                |_frame| {},
            )
            .await
            .expect("URL variant request must succeed");
            assert_eq!(res.parsed.subject, "chore: url probe");
        }

        let recorded = url_server.recorded_requests();
        assert_eq!(recorded.len(), base_variants.len());
        let expected_auth = format!("Bearer {test_key}");
        for (req, (_, expected_path)) in recorded.iter().zip(base_variants.iter()) {
            assert_eq!(req.method, "POST");
            assert_eq!(req.path, *expected_path);
            assert_eq!(req.header("authorization"), Some(expected_auth.as_str()));
            let body_json: Value =
                serde_json::from_str(&req.body_utf8()).expect("request body must be valid JSON");
            assert_eq!(body_json["model"], json!("gpt-4o-mini"));
            assert_eq!(body_json["stream"], json!(true));
        }

        // ==================== 2. SseIncrementalDecoder 逐字节跨 UTF-8 与跨 SSE 帧边界解码 ====================
        let direct_sse = format!(
            ": keep-alive comment\r\n\r\n{}{}{}",
            sse_delta_event("feat(ai): 中文多字节与表情 🚀✨"),
            sse_delta_event("\n\n正文验证 🎉"),
            sse_done_event()
        );
        let mut decoder = SseIncrementalDecoder::new();
        let mut direct_out = String::new();
        for &byte in direct_sse.as_bytes() {
            let pieces = decoder
                .feed_bytes(&[byte])
                .expect("1-byte incremental SSE feed must succeed");
            for piece in pieces {
                assert!(
                    !piece.contains('\u{FFFD}'),
                    "UTF-8 replacement char leaked in decoder piece: {piece:?}"
                );
                direct_out.push_str(&piece);
            }
        }
        for piece in decoder.finish().expect("decoder finish must succeed") {
            assert!(!piece.contains('\u{FFFD}'));
            direct_out.push_str(&piece);
        }
        assert!(decoder.is_done());
        assert_eq!(direct_out, "feat(ai): 中文多字节与表情 🚀✨\n\n正文验证 🎉");

        // ==================== 3. 外层 Fence 剥离 + 未闭合围栏 + 内部代码块保留 ====================
        let unclosed_fence = "```gitcommit\nfeat(ai): 未闭合围栏保持原样\n\n保留第一行围栏。";
        assert_eq!(strip_outer_commit_fence(unclosed_fence), unclosed_fence);

        let inner_only = "fix(diff): 仅内部代码块不剥离\n\n```rust\nlet x = 1;\n```\n\n尾部说明。";
        assert_eq!(strip_outer_commit_fence(inner_only), inner_only);
        let parsed_inner_only: AiParsedCommitMessage = parse_commit_message(inner_only);
        assert_eq!(parsed_inner_only.subject, "fix(diff): 仅内部代码块不剥离");
        assert_eq!(
            parsed_inner_only.body,
            "```rust\nlet x = 1;\n```\n\n尾部说明。"
        );

        // ==================== 4. 端到端跨字节 UTF-8 + 外层 ```gitcommit 围栏 + Rust→TS 线格式回放契约 ====================
        let fenced_message = concat!(
            "\n```gitcommit\n",
            "feat(ai): 修复跨字节 UTF-8 解码与提交消息解析 🚀✨🎉\n",
            "\n",
            "第一段说明：完整保留中文字符与表情符号，杜绝替换乱码。\n",
            "\n",
            "第二段包含内部代码块示例：\n",
            "```rust\n",
            "fn preserve_inner_code_block() {\n",
            "    println!(\"保留内部围栏\");\n",
            "}\n",
            "```\n",
            "\n",
            "第三段总结：多段正文与换行结构完全一致。\n",
            "```\n"
        );

        // 拆成多条 SSE data 事件后再按 1/2/3/4 字节刻意在中文与 emoji 字节中间切断
        let mut full_sse_stream = String::new();
        let chars: Vec<char> = fenced_message.chars().collect();
        for piece in chars.chunks(11) {
            let segment: String = piece.iter().collect();
            full_sse_stream.push_str(&sse_delta_event(&segment));
        }
        full_sse_stream.push_str(sse_done_event());

        let utf8_script = SseScript::new().push_split_str(
            &full_sse_stream,
            &[1, 2, 1, 3, 2, 1, 4, 1, 2, 5, 1, 1],
            Duration::ZERO,
        );
        let utf8_server =
            MockSseServer::start(utf8_script).expect("start UTF-8 split MockSseServer");

        let config = make_ai_config(
            format!("http://{}", utf8_server.addr()),
            2_000,
            "openai-url",
        );
        keychain
            .seed_configured_account_with_endpoint("openai-url", &config.base_url)
            .expect("bind UTF-8 mock SSE endpoint");
        let identity = make_ai_identity("req-10d3-utf8-ok", "op-10d3-utf8-ok");
        let collected_frames: Arc<Mutex<Vec<IpcStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let frames_cb = Arc::clone(&collected_frames);

        let generation: AiGenerationResult = stream_commit_message(
            &config,
            &identity,
            &context,
            &keychain,
            AiCancelHandle::new(),
            42,
            move |frame| {
                frames_cb.lock().expect("lock collected frames").push(frame);
            },
        )
        .await
        .expect("end-to-end UTF-8 fenced SSE stream must succeed");

        assert!(
            !generation.raw_text.contains('\u{FFFD}'),
            "raw_text must not contain U+FFFD: {:?}",
            generation.raw_text
        );
        assert_eq!(generation.raw_text, fenced_message);
        assert_eq!(
            generation.parsed.subject,
            "feat(ai): 修复跨字节 UTF-8 解码与提交消息解析 🚀✨🎉"
        );
        assert_eq!(
            generation.parsed.body,
            concat!(
                "第一段说明：完整保留中文字符与表情符号，杜绝替换乱码。\n",
                "\n",
                "第二段包含内部代码块示例：\n",
                "```rust\n",
                "fn preserve_inner_code_block() {\n",
                "    println!(\"保留内部围栏\");\n",
                "}\n",
                "```\n",
                "\n",
                "第三段总结：多段正文与换行结构完全一致。"
            )
        );

        let frames = collected_frames
            .lock()
            .expect("read collected frames")
            .clone();
        assert_eq!(frames.last(), Some(&generation.terminal_frame));

        let mut delta_concat = String::new();
        for frame in &frames {
            if let IpcStreamFrame::Delta { chunk, .. } = frame {
                assert!(!chunk.contains('\u{FFFD}'));
                delta_concat.push_str(chunk);
            }
        }
        assert_eq!(delta_concat, fenced_message);

        // 校验 Rust→TS JSON 线格式契约（camelCase 字段、递增 seq、唯一 Completed 终态、stateVersion == 42）
        let wire_items = assert_stream_frames_wire_contract(
            &frames,
            "req-10d3-utf8-ok",
            "op-10d3-utf8-ok",
            "completed",
        );
        assert_eq!(
            wire_items
                .last()
                .and_then(|v| v.get("stateVersion"))
                .and_then(Value::as_u64),
            Some(42)
        );
    });
}

#[test]
fn wave_10d3_a11_a12_ai_sse_idle_timeout_cancel_and_keychain_redaction() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let context = sample_ai_commit_context();

        // ==================== 1. 空闲超时 -> Failed 终态 + 服务端观测到客户端断开 ====================
        let idle_backend = Arc::new(InMemoryKeychainBackend::new());
        idle_backend.seed("openai-idle", "sk-wave10d-idle-key-1234567890");
        let idle_keychain = KeychainManager::with_backend(
            Arc::clone(&idle_backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );

        let idle_script = SseScript::new()
            .push_chunk_str(&sse_delta_event("feat: partial before idle"), Duration::ZERO)
            .with_hang_after_chunks(true);
        let idle_server =
            MockSseServer::start(idle_script).expect("start idle timeout MockSseServer");

        let idle_config = make_ai_config(
            format!("http://{}", idle_server.addr()),
            150,
            "openai-idle",
        );
        idle_keychain
            .seed_configured_account_with_endpoint("openai-idle", &idle_config.base_url)
            .expect("bind idle mock SSE endpoint");
        let idle_identity = make_ai_identity("req-10d3-idle-timeout", "op-10d3-idle-timeout");
        let idle_frames_arc: Arc<Mutex<Vec<IpcStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let idle_frames_cb = Arc::clone(&idle_frames_arc);

        let idle_err = stream_commit_message(
            &idle_config,
            &idle_identity,
            &context,
            &idle_keychain,
            AiCancelHandle::new(),
            11,
            move |frame| {
                idle_frames_cb
                    .lock()
                    .expect("lock idle frames")
                    .push(frame);
            },
        )
        .await
        .expect_err("hanging SSE stream must trigger idle timeout error");
        assert_ne!(idle_err.code, AppErrorCode::Cancelled);

        let idle_frames = idle_frames_arc.lock().expect("read idle frames").clone();
        assert!(idle_frames
            .iter()
            .any(|f| matches!(f, IpcStreamFrame::Delta { .. })));
        let _ = assert_stream_frames_wire_contract(
            &idle_frames,
            "req-10d3-idle-timeout",
            "op-10d3-idle-timeout",
            "failed",
        );

        assert_mock_server_client_disconnected(&idle_server, 0, "idle timeout");

        // ==================== 2. 首帧前取消（搭配 AiStreamSessionRegistry） ====================
        let registry = AiStreamSessionRegistry::new();
        let pre_first_server = Arc::new(
            MockSseServer::start(SseScript::new().with_hang_after_chunks(true))
                .expect("start pre-first-frame cancel MockSseServer"),
        );

        let pre_cancel = AiCancelHandle::new();
        assert!(!pre_cancel.is_cancelled());
        registry
            .register("req-10d3-cancel-pre", pre_cancel.clone())
            .expect("register pre-first cancel handle");
        assert!(registry.contains("req-10d3-cancel-pre"));

        let server_watcher = Arc::clone(&pre_first_server);
        let registry_canceller = registry.clone();
        let cancel_task = tokio::spawn(async move {
            let deadline = Instant::now() + Duration::from_secs(3);
            while server_watcher.recorded_requests().is_empty() {
                if Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(registry_canceller.cancel("req-10d3-cancel-pre"));
        });

        let pre_config = make_ai_config(
            format!("http://{}", pre_first_server.addr()),
            5_000,
            "openai-idle",
        );
        idle_keychain
            .seed_configured_account_with_endpoint("openai-idle", &pre_config.base_url)
            .expect("bind pre-first-frame cancel mock SSE endpoint");
        let pre_identity = make_ai_identity("req-10d3-cancel-pre", "op-10d3-cancel-pre");
        let pre_frames_arc: Arc<Mutex<Vec<IpcStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let pre_frames_cb = Arc::clone(&pre_frames_arc);

        let pre_err = stream_commit_message(
            &pre_config,
            &pre_identity,
            &context,
            &idle_keychain,
            pre_cancel.clone(),
            12,
            move |frame| {
                pre_frames_cb
                    .lock()
                    .expect("lock pre-cancel frames")
                    .push(frame);
            },
        )
        .await
        .expect_err("pre-first-frame cancellation must return Cancelled");
        cancel_task.await.expect("pre-cancel task join");

        assert_eq!(pre_err.code, AppErrorCode::Cancelled);
        assert!(pre_cancel.is_cancelled());

        let pre_frames = pre_frames_arc.lock().expect("read pre-cancel frames").clone();
        assert_eq!(
            pre_frames.len(),
            1,
            "pre-first-frame cancellation must emit strictly 1 Cancelled frame, got {pre_frames:?}"
        );
        let _ = assert_stream_frames_wire_contract(
            &pre_frames,
            "req-10d3-cancel-pre",
            "op-10d3-cancel-pre",
            "cancelled",
        );

        assert_mock_server_client_disconnected(&pre_first_server, 0, "pre-first-frame cancel");

        let removed_pre = registry
            .remove("req-10d3-cancel-pre")
            .expect("registry must remove registered pre-cancel handle");
        assert!(removed_pre.is_cancelled());
        assert!(!registry.contains("req-10d3-cancel-pre"));

        // ==================== 3. 流中取消（收到首帧 Delta 后立刻取消并关闭连接） ====================
        let mid_script = SseScript::new()
            .push_chunk_str(&sse_delta_event("feat(ai): first streamed chunk"), Duration::ZERO)
            .with_hang_after_chunks(true);
        let mid_server =
            MockSseServer::start(mid_script).expect("start mid-stream cancel MockSseServer");

        let mid_cancel = AiCancelHandle::new();
        registry
            .register("req-10d3-cancel-mid", mid_cancel.clone())
            .expect("register mid-stream cancel handle");
        assert!(registry.contains("req-10d3-cancel-mid"));

        let mid_config = make_ai_config(
            format!("http://{}", mid_server.addr()),
            5_000,
            "openai-idle",
        );
        idle_keychain
            .seed_configured_account_with_endpoint("openai-idle", &mid_config.base_url)
            .expect("bind mid-stream cancel mock SSE endpoint");
        let mid_identity = make_ai_identity("req-10d3-cancel-mid", "op-10d3-cancel-mid");
        let mid_frames_arc: Arc<Mutex<Vec<IpcStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let mid_frames_cb = Arc::clone(&mid_frames_arc);
        let mid_registry_cb = registry.clone();
        let mid_cancel_triggered = Arc::new(AtomicBool::new(false));
        let mid_cancel_flag = Arc::clone(&mid_cancel_triggered);

        let mid_err = stream_commit_message(
            &mid_config,
            &mid_identity,
            &context,
            &idle_keychain,
            mid_cancel.clone(),
            13,
            move |frame| {
                let is_delta = matches!(frame, IpcStreamFrame::Delta { .. });
                mid_frames_cb
                    .lock()
                    .expect("lock mid-cancel frames")
                    .push(frame);
                if is_delta && !mid_cancel_flag.swap(true, Ordering::SeqCst) {
                    assert!(mid_registry_cb.cancel("req-10d3-cancel-mid"));
                }
            },
        )
        .await
        .expect_err("mid-stream cancellation must return Cancelled");

        assert_eq!(mid_err.code, AppErrorCode::Cancelled);
        assert!(mid_cancel.is_cancelled());
        assert!(mid_cancel_triggered.load(Ordering::SeqCst));

        let mid_frames = mid_frames_arc.lock().expect("read mid-cancel frames").clone();
        assert!(
            mid_frames
                .iter()
                .any(|f| matches!(f, IpcStreamFrame::Delta { .. })),
            "mid-stream cancel must have observed at least one Delta frame"
        );
        assert_eq!(
            mid_frames
                .iter()
                .filter(|f| matches!(f, IpcStreamFrame::Cancelled { .. }))
                .count(),
            1
        );
        let _ = assert_stream_frames_wire_contract(
            &mid_frames,
            "req-10d3-cancel-mid",
            "op-10d3-cancel-mid",
            "cancelled",
        );

        assert_mock_server_client_disconnected(&mid_server, 0, "mid-stream cancel");
        assert!(registry.remove("req-10d3-cancel-mid").is_some());

        // ==================== 4. API Key 按需读取 + HTTP 401 (AuthFailed) & HTTP 500 零明文泄漏 ====================
        let secret_401 = "sk-wave10d-auth401-super-secret-99887766";
        let secret_500 = "opaque-wave10d-http500-secret-55443322";

        let sec_backend = Arc::new(InMemoryKeychainBackend::new());
        sec_backend.seed("acct-401", secret_401);
        sec_backend.seed("acct-500", secret_500);
        let sec_keychain = KeychainManager::with_backend(
            Arc::clone(&sec_backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );
        sec_keychain.seed_configured_accounts(["acct-401".to_string(), "acct-500".to_string()]);

        // 构造管理器与查询已配置状态绝不触碰底层钥匙串读取
        assert!(sec_keychain
            .is_configured("acct-401")
            .expect("check configured"));
        assert_eq!(
            sec_backend.get_calls(),
            0,
            "KeychainManager startup and configuration queries must perform 0 secret reads"
        );

        // 4a. Key 缺失 -> 按需读取失败并返回 AuthFailed + 唯一 Failed 帧
        let body_401 = format!(
            r#"{{"error":{{"message":"Invalid API key: Bearer {secret_401} raw={secret_401} api_key={secret_401}"}}}}"#
        );
        let body_500 = format!(
            r#"{{"error":{{"message":"Upstream panic echoing {secret_500} and token={secret_500}"}}}}"#
        );
        let err_server = MockSseServer::start_sequence(vec![
            SseScript::new()
                .with_status(401, "Unauthorized")
                .with_header("Content-Type", "application/json")
                .with_header("Content-Length", body_401.len().to_string())
                .push_chunk_str(&body_401, Duration::ZERO),
            SseScript::new()
                .with_status(500, "Internal Server Error")
                .with_header("Content-Type", "application/json")
                .with_header("Content-Length", body_500.len().to_string())
                .push_chunk_str(&body_500, Duration::ZERO),
        ])
        .expect("start 401/500 MockSseServer");

        let err_server_url = format!("http://{}", err_server.addr());
        sec_keychain
            .seed_configured_account_with_endpoint("acct-401", &err_server_url)
            .expect("bind acct-401 to 401/500 mock server");
        sec_keychain
            .seed_configured_account_with_endpoint("acct-500", &err_server_url)
            .expect("bind acct-500 to 401/500 mock server");

        let missing_cfg = make_ai_config(err_server_url.clone(), 2_000, "acct-missing");
        let missing_id = make_ai_identity("req-10d3-missing-key", "op-10d3-missing-key");
        let missing_frames_arc: Arc<Mutex<Vec<IpcStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let missing_frames_cb = Arc::clone(&missing_frames_arc);

        let missing_err = stream_commit_message(
            &missing_cfg,
            &missing_id,
            &context,
            &sec_keychain,
            AiCancelHandle::new(),
            14,
            move |frame| {
                missing_frames_cb
                    .lock()
                    .expect("lock missing-key frames")
                    .push(frame);
            },
        )
        .await
        .expect_err("missing API key must fail");
        assert_eq!(missing_err.code, AppErrorCode::AuthFailed);
        assert_eq!(
            missing_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str),
            Some("ai_endpoint_binding_missing")
        );
        assert_eq!(
            sec_backend.get_calls(),
            0,
            "unbound/missing account must be rejected before reading OS keychain"
        );
        assert!(err_server.recorded_requests().is_empty());
        let missing_frames = missing_frames_arc
            .lock()
            .expect("read missing-key frames")
            .clone();
        let _ = assert_stream_frames_wire_contract(
            &missing_frames,
            "req-10d3-missing-key",
            "op-10d3-missing-key",
            "failed",
        );

        // 4b. HTTP 401 -> AuthFailed，错误诊断与 Failed 帧绝不泄露明文 Key
        let cfg_401 = make_ai_config(err_server_url.clone(), 2_000, "acct-401");
        let id_401 = make_ai_identity("req-10d3-http-401", "op-10d3-http-401");
        let frames_401_arc: Arc<Mutex<Vec<IpcStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let frames_401_cb = Arc::clone(&frames_401_arc);

        let err_401 = stream_commit_message(
            &cfg_401,
            &id_401,
            &context,
            &sec_keychain,
            AiCancelHandle::new(),
            15,
            move |frame| {
                frames_401_cb.lock().expect("lock 401 frames").push(frame);
            },
        )
        .await
        .expect_err("HTTP 401 must fail with AuthFailed");
        assert_eq!(err_401.code, AppErrorCode::AuthFailed);
        assert_eq!(
            sec_backend.get_calls(),
            1,
            "acct-401 must be read on-demand exactly once"
        );

        let frames_401 = frames_401_arc.lock().expect("read 401 frames").clone();
        let _ = assert_stream_frames_wire_contract(
            &frames_401,
            "req-10d3-http-401",
            "op-10d3-http-401",
            "failed",
        );
        let err_401_json = serde_json::to_string(&err_401).expect("serialize err_401");
        let frames_401_json = serde_json::to_string(&frames_401).expect("serialize frames_401");
        assert!(
            !err_401.message.contains(secret_401),
            "HTTP 401 error message leaked plaintext API key"
        );
        assert!(
            !err_401_json.contains(secret_401),
            "HTTP 401 serialized AppError leaked plaintext API key"
        );
        assert!(
            !frames_401_json.contains(secret_401),
            "HTTP 401 Failed stream frame leaked plaintext API key"
        );

        // 4c. HTTP 500 -> 失败终态，错误诊断与 Failed 帧绝不泄露非 sk- 前缀明文 Key
        let cfg_500 = make_ai_config(err_server_url, 2_000, "acct-500");
        let id_500 = make_ai_identity("req-10d3-http-500", "op-10d3-http-500");
        let frames_500_arc: Arc<Mutex<Vec<IpcStreamFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let frames_500_cb = Arc::clone(&frames_500_arc);

        let err_500 = stream_commit_message(
            &cfg_500,
            &id_500,
            &context,
            &sec_keychain,
            AiCancelHandle::new(),
            16,
            move |frame| {
                frames_500_cb.lock().expect("lock 500 frames").push(frame);
            },
        )
        .await
        .expect_err("HTTP 500 must fail");
        assert_ne!(err_500.code, AppErrorCode::AuthFailed);
        assert_ne!(err_500.code, AppErrorCode::Cancelled);
        assert_eq!(
            sec_backend.get_calls(),
            2,
            "acct-500 must be read on-demand exactly once"
        );

        let frames_500 = frames_500_arc.lock().expect("read 500 frames").clone();
        let _ = assert_stream_frames_wire_contract(
            &frames_500,
            "req-10d3-http-500",
            "op-10d3-http-500",
            "failed",
        );
        let err_500_json = serde_json::to_string(&err_500).expect("serialize err_500");
        let frames_500_json = serde_json::to_string(&frames_500).expect("serialize frames_500");
        assert!(
            !err_500.message.contains(secret_500),
            "HTTP 500 error message leaked plaintext API key"
        );
        assert!(
            !err_500_json.contains(secret_500),
            "HTTP 500 serialized AppError leaked plaintext API key"
        );
        assert!(
            !frames_500_json.contains(secret_500),
            "HTTP 500 Failed stream frame leaked plaintext API key"
        );
    });
}

#[test]
fn wave_10d1_diff_hardening_scope_live_stale_multihunk_utf8_cap_binary_delete_and_filter() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());

        let repo = FixtureRepo::normal_repo(10_405);
        isolate_local_commit_config(&repo);

        // 1. 准备 P1-04 / P1-05 / P1-06 / P1-07 / P2-01 基线提交
        repo.try_write_repo_file(".gitignore", b"*.ignored\n*.tracked_secret\n")
            .expect("write .gitignore");
        repo.try_write_repo_file("assets/seed.txt", b"asset seed\n")
            .expect("write assets/seed.txt");
        repo.try_write_repo_file("tracked.tracked_secret", b"secret_v1\n")
            .expect("write tracked ignored file");
        repo.try_write_repo_file("p105_staged.txt", b"staged_v1\n")
            .expect("write p105_staged.txt");

        let mut base_multi_hunk = String::new();
        for i in 0..700 {
            let _ = writeln!(base_multi_hunk, "top-old-{i:04}");
        }
        for i in 0..20 {
            let _ = writeln!(base_multi_hunk, "stable-middle-context-{i:02}");
        }
        for i in 0..900 {
            let _ = writeln!(base_multi_hunk, "bot-old-{i:04}");
        }
        repo.try_write_repo_file("multi_hunk_large.txt", base_multi_hunk.as_bytes())
            .expect("write multi_hunk_large baseline");

        let deleted_bin_len = 204_800usize;
        let mut deleted_bin_payload = vec![0xab; deleted_bin_len];
        deleted_bin_payload[0] = 0x89;
        deleted_bin_payload[4] = 0x00;
        repo.try_write_repo_file("assets/deleted_200k.bin", &deleted_bin_payload)
            .expect("write 200 KiB binary");

        run_fixture_git_ok(
            &repo,
            &[
                "add",
                ".gitignore",
                "assets/seed.txt",
                "p105_staged.txt",
                "multi_hunk_large.txt",
                "assets/deleted_200k.bin",
            ],
        );
        run_fixture_git_ok(&repo, &["add", "-f", "tracked.tracked_secret"]);
        run_fixture_git_ok(
            &repo,
            &["commit", "-m", "chore: seed 10D.1 hardening fixtures"],
        );

        // 构造变更状态：已跟踪忽略修改、未跟踪忽略、P1-05 大文件与已暂存修改、P1-06 双大 Hunk、P1-07 超 128 KiB UTF-8 单行、P2-01 暂存删除二进制
        repo.try_write_repo_file("tracked.tracked_secret", b"secret_v2\n")
            .expect("edit tracked ignored file");
        repo.try_write_repo_file("untracked.ignored", b"must never be exposed\n")
            .expect("write ignored untracked file");

        let mut p105_big = String::new();
        for i in 0..(MAX_DIFF_LINES + 20) {
            let _ = writeln!(p105_big, "p105-orig-line-{i:04}");
        }
        repo.try_write_repo_file("p105_chunked.txt", p105_big.as_bytes())
            .expect("write p105_chunked.txt");
        repo.try_write_repo_file("p105_staged.txt", b"staged_v2\n")
            .expect("edit p105_staged.txt");
        run_fixture_git_ok(&repo, &["add", "p105_staged.txt"]);

        let mut mod_multi_hunk = String::new();
        for i in 0..700 {
            let _ = writeln!(mod_multi_hunk, "top-new-{i:04}");
        }
        for i in 0..20 {
            let _ = writeln!(mod_multi_hunk, "stable-middle-context-{i:02}");
        }
        for i in 0..900 {
            let _ = writeln!(mod_multi_hunk, "bot-new-{i:04}");
        }
        repo.try_write_repo_file("multi_hunk_large.txt", mod_multi_hunk.as_bytes())
            .expect("edit multi_hunk_large.txt");

        // 1 字节 ASCII + 40,000 个 4 字节 emoji（160,001 字节）与 50,000 个 3 字节汉字（150,000 字节），128 KiB 边界落在多字节内部
        let emoji_line = format!("a{}", "🚀".repeat(40_000));
        let cjk_line = "中".repeat(50_000);
        assert!(emoji_line.len() > DIFF_CHUNK_MAX_BYTES);
        assert!(cjk_line.len() > DIFF_CHUNK_MAX_BYTES);
        let utf8_giant_payload = format!("{emoji_line}\n{cjk_line}\n");
        repo.try_write_repo_file("giant_utf8_single_line.txt", utf8_giant_payload.as_bytes())
            .expect("write giant_utf8_single_line.txt");

        run_fixture_git_ok(&repo, &["rm", "assets/deleted_200k.bin"]);

        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open 10D.1 hardening repo");

        // 快照采集后外部新创建的未跟踪文件（不在快照允许范围内）
        repo.try_write_repo_file("out_of_snapshot.txt", b"created after snapshot\n")
            .expect("write out_of_snapshot.txt");

        // ==================== P1-04：拒绝 .git/HEAD、目录、忽略未跟踪与快照外文件；放行已跟踪忽略文件 ====================
        for disallowed in [
            ".git/HEAD",
            ".git/config",
            ".GIT/HEAD",
            "assets",
            "untracked.ignored",
            "out_of_snapshot.txt",
        ] {
            for basis in [DiffBasis::Unstaged, DiffBasis::Staged] {
                let err = read_file_diff_with_env(
                    &handle,
                    DiffRequest {
                        repo_id: snap.repo_id.clone(),
                        repo_path: disallowed.to_string(),
                        basis,
                        ignore_whitespace: false,
                        state_version: snap.state_version,
                        index_version: snap.index_version,
                        request_id: Some(format!("req-p104-{disallowed}")),
                        hunk_index: None,
                        chunk_index: None,
                        commit_oid: None,
                        parent_oid: None,
                    },
                    &env_state,
                )
                .await
                .expect_err("disallowed diff path must be rejected");
                assert_eq!(
                    err.code,
                    AppErrorCode::InvalidInput,
                    "path '{disallowed}' ({basis:?}) must return InvalidInput, got {err:?}"
                );
            }
        }

        let tracked_ignored = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "tracked.tracked_secret".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-p104-tracked-ignored".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("tracked ignored file must remain readable");
        assert!(tracked_ignored
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Deletion && l.content == "secret_v1"));
        assert!(tracked_ignored
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Addition && l.content == "secret_v2"));

        // ==================== P1-06 + P2-02：多 Hunk 独立 offset 与单片响应 chunks 仅含目标 Hunk ====================
        let multi_summary = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "multi_hunk_large.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-p106-summary".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("multi-hunk summary must succeed");
        assert!(multi_summary.summary_only);
        assert_eq!(multi_summary.hunk_count, 2);

        let h0_slices: Vec<DiffChunkSlice> = multi_summary
            .chunks
            .iter()
            .filter(|c| c.hunk_index == 0)
            .cloned()
            .collect();
        let h1_slices: Vec<DiffChunkSlice> = multi_summary
            .chunks
            .iter()
            .filter(|c| c.hunk_index == 1)
            .cloned()
            .collect();
        assert!(h0_slices.len() >= 2);
        assert!(h1_slices.len() >= 2);
        assert_eq!(h0_slices[0].offset_lines, 0);
        assert_eq!(h1_slices[0].offset_lines, 0);

        let h1_chunk0 = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "multi_hunk_large.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-p106-h1-c0".to_string()),
                hunk_index: Some(1),
                chunk_index: Some(0),
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("fetching hunk 1 chunk 0 must succeed");
        assert_eq!(h1_chunk0.chunks, h1_slices);
        assert!(h1_chunk0
            .chunks
            .iter()
            .all(|c| c.hunk_index == 1 && c.hunk_id == "hunk-1"));

        let spliced_multi = fetch_and_splice_all_chunks(
            &handle,
            &snap,
            "multi_hunk_large.txt",
            DiffBasis::Unstaged,
            &multi_summary,
        )
        .await;
        assert!(spliced_multi
            .iter()
            .any(|l| l.hunk_id == "hunk-0" && l.content == "top-new-0000"));
        assert!(spliced_multi
            .iter()
            .any(|l| l.hunk_id == "hunk-1" && l.content == "bot-new-0899"));

        // ==================== P1-07：>128 KiB 单行切分为多个 <=128 KiB UTF-8 安全续片并无损还原 ====================
        let giant_summary = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "giant_utf8_single_line.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-p107-summary".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("giant UTF-8 single-line summary must succeed");
        assert!(giant_summary.summary_only);
        assert_eq!(giant_summary.total_lines, 2);
        assert_eq!(giant_summary.total_bytes, emoji_line.len() + cjk_line.len());
        assert!(
            giant_summary.chunks.len() >= 3,
            "two >128 KiB lines must split into >=3 bounded chunks, got {}",
            giant_summary.chunks.len()
        );
        for slice in &giant_summary.chunks {
            assert!(slice.byte_size <= DIFF_CHUNK_MAX_BYTES);
            let part = read_file_diff(
                &handle,
                DiffRequest {
                    repo_id: snap.repo_id.clone(),
                    repo_path: "giant_utf8_single_line.txt".to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap.state_version,
                    index_version: snap.index_version,
                    request_id: Some(format!("req-p107-c{}", slice.chunk_index)),
                    hunk_index: Some(slice.hunk_index),
                    chunk_index: Some(slice.chunk_index),
                    commit_oid: None,
                    parent_oid: None,
                },
            )
            .await
            .expect("fetching giant UTF-8 continuation chunk must succeed");
            for line in &part.lines {
                assert!(
                    !line.content.contains('\u{FFFD}'),
                    "UTF-8 continuation slice must never split multi-byte characters"
                );
            }
        }

        let spliced_giant = fetch_and_splice_all_chunks(
            &handle,
            &snap,
            "giant_utf8_single_line.txt",
            DiffBasis::Unstaged,
            &giant_summary,
        )
        .await;
        assert_eq!(spliced_giant.len(), 2);
        assert_eq!(spliced_giant[0].kind, DiffLineKind::Addition);
        assert_eq!(spliced_giant[0].new_line_number, Some(1));
        assert_eq!(spliced_giant[0].content, emoji_line);
        assert_eq!(spliced_giant[1].kind, DiffLineKind::Addition);
        assert_eq!(spliced_giant[1].new_line_number, Some(2));
        assert_eq!(spliced_giant[1].content, cjk_line);

        // ==================== P2-01：暂存删除二进制文件返回旧 HEAD blob 真实字节数 ====================
        let deleted_bin_diff = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "assets/deleted_200k.bin".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-p201-bin-delete".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("staged deleted binary diff must succeed");
        assert_eq!(deleted_bin_diff.kind, DiffKind::Binary);
        assert!(deleted_bin_diff.summary_only);
        assert_eq!(deleted_bin_diff.total_bytes, deleted_bin_len);
        assert!(
            deleted_bin_diff
                .content_text
                .as_deref()
                .is_some_and(|text| text.contains("204800 bytes")),
            "expected real HEAD blob byte count 204800 bytes, got {:?}",
            deleted_bin_diff.content_text
        );

        // ==================== P1-05：首包后外部修改工作区 / Index 再拉分片必返 StaleState ====================
        let p105_summary = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "p105_chunked.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-p105-summary".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("initial p105 summary must succeed");
        assert!(p105_summary.summary_only);

        std::thread::sleep(Duration::from_millis(20));
        let p105_mutated = format!(
            "{}extra-mutated-tail\n",
            p105_big.replace("p105-orig-line-0000", "p105-mutated-line-0000")
        );
        repo.try_write_repo_file("p105_chunked.txt", p105_mutated.as_bytes())
            .expect("externally mutate p105_chunked.txt");

        let wt_stale_err = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "p105_chunked.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-p105-wt-chunk".to_string()),
                hunk_index: Some(0),
                chunk_index: Some(0),
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect_err("external worktree edit after summary must return StaleState");
        assert_eq!(wt_stale_err.code, AppErrorCode::StaleState);
        assert_eq!(wt_stale_err.latest_state_version, Some(snap.state_version));
        assert_eq!(wt_stale_err.latest_index_version, Some(snap.index_version));

        // 刷新后再在外部改写 .git/index（未刷新句柄）-> Staged 读取必返 StaleState
        let snap_refreshed = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh after external worktree edit");
        repo.try_write_repo_file("p105_staged.txt", b"staged_v3_external\n")
            .expect("externally edit p105_staged.txt");
        run_fixture_git_ok(&repo, &["add", "p105_staged.txt"]);

        let idx_stale_err = read_file_diff(
            &handle,
            DiffRequest {
                repo_id: snap_refreshed.repo_id.clone(),
                repo_path: "p105_staged.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap_refreshed.state_version,
                index_version: snap_refreshed.index_version,
                request_id: Some("req-p105-idx-drift".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect_err("external index mutation without refresh must return StaleState");
        assert_eq!(idx_stale_err.code, AppErrorCode::StaleState);
        assert_eq!(
            idx_stale_err.latest_state_version,
            Some(snap_refreshed.state_version)
        );
        assert_eq!(
            idx_stale_err.latest_index_version,
            Some(snap_refreshed.index_version)
        );

        // ==================== P2-02（a08）：结构化 read_file_diff 在缺失 LFS/Filter 驱动下安全只读降级 ====================
        let filter_repo = FixtureRepo::normal_repo(10_406);
        isolate_local_commit_config(&filter_repo);
        filter_repo
            .try_write_repo_file(
                ".gitattributes",
                b"*.lfs filter=lfs diff=lfs merge=lfs -text\n",
            )
            .expect("write .gitattributes");
        filter_repo
            .try_write_repo_file(
                "weights.lfs",
                b"version https://git-lfs.github.com/spec/v1\noid sha256:1111111111111111111111111111111111111111111111111111111111111111\nsize 1024\n",
            )
            .expect("write weights.lfs v1");
        run_fixture_git_ok(&filter_repo, &["add", ".gitattributes", "weights.lfs"]);
        run_fixture_git_ok(&filter_repo, &["commit", "-m", "chore: seed lfs pointer"]);

        run_fixture_git_ok(
            &filter_repo,
            &["config", "--local", "filter.lfs.clean", "turret-missing-lfs-clean"],
        );
        run_fixture_git_ok(
            &filter_repo,
            &["config", "--local", "filter.lfs.smudge", "turret-missing-lfs-smudge"],
        );
        run_fixture_git_ok(&filter_repo, &["config", "--local", "filter.lfs.required", "true"]);
        run_fixture_git_ok(
            &filter_repo,
            &["config", "--local", "diff.lfs.textconv", "turret-missing-lfs-textconv"],
        );

        filter_repo
            .try_write_repo_file(
                "weights.lfs",
                b"version https://git-lfs.github.com/spec/v1\noid sha256:2222222222222222222222222222222222222222222222222222222222222222\nsize 2048\n",
            )
            .expect("write weights.lfs v2");

        let (filter_handle, filter_snap) = manager
            .open_repo_handle(filter_repo.path(), None)
            .await
            .expect("open LFS/Filter fixture repo");
        let lfs_diff = read_file_diff(
            &filter_handle,
            DiffRequest {
                repo_id: filter_snap.repo_id.clone(),
                repo_path: "weights.lfs".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: filter_snap.state_version,
                index_version: filter_snap.index_version,
                request_id: Some("req-p202-lfs-filter".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("structured read_file_diff must succeed under missing LFS filter driver");
        assert_eq!(lfs_diff.kind, DiffKind::Text);
        assert!(lfs_diff
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Deletion && l.content == "size 1024"));
        assert!(lfs_diff
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Addition && l.content == "size 2048"));
    });
}

#[test]
fn wave_10d3_p1_22_real_rust_to_ts_stream_replay_fixture_contract() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let fixture: Value = serde_json::from_str(AI_STREAM_REPLAY_FIXTURE)
            .expect("10d-ai-stream-replay.json must be valid JSON");
        assert_eq!(fixture["schemaVersion"], json!(1));
        assert_eq!(
            fixture["producer"],
            json!("src-tauri/tests/wave_10d.rs::stream_commit_message")
        );
        let cases = fixture["cases"]
            .as_array()
            .expect("replay fixture must contain cases array");
        assert_eq!(cases.len(), 3);

        let extract_identity = |case_val: &Value| -> (AiStreamIdentity, u64) {
            let id_obj = &case_val["identity"];
            let identity = AiStreamIdentity {
                request_id: id_obj["requestId"]
                    .as_str()
                    .expect("identity.requestId")
                    .to_string(),
                operation_id: id_obj["operationId"]
                    .as_str()
                    .expect("identity.operationId")
                    .to_string(),
                repo_id: id_obj["repoId"]
                    .as_str()
                    .expect("identity.repoId")
                    .to_string(),
                index_version: id_obj["indexVersion"]
                    .as_u64()
                    .expect("identity.indexVersion"),
                draft_revision: id_obj["draftRevision"]
                    .as_u64()
                    .expect("identity.draftRevision"),
            };
            let state_version = case_val["stateVersion"]
                .as_u64()
                .expect("case.stateVersion");
            (identity, state_version)
        };

        let make_replay_context = |index_version: u64| -> AiCommitContext {
            let mut ctx = sample_ai_commit_context();
            ctx.index_version = index_version;
            ctx
        };

        let backend = Arc::new(InMemoryKeychainBackend::new());
        backend.seed("replay-safe", "sk-replay-utf8-safe-key-1122334455");

        // ==================== Case 1: utf8-nested-fence-completed ====================
        let case_ok = &cases[0];
        assert_eq!(case_ok["id"], json!("utf8-nested-fence-completed"));
        let (id_ok, state_ver_ok) = extract_identity(case_ok);
        let ctx_ok = make_replay_context(id_ok.index_version);

        let ok_chunks = [
            "\n```gitcommit\nfeat(ai): 修复跨字节 UTF-8 解码与提交消息解析 🚀✨🎉\n\n",
            "第一段说明：完整保留中文字符与表情符号，杜绝替换乱码。\n\n",
            "第二段包含内部代码块示例：\n```rust\nfn preserve_inner_code_block() {\n    println!(\"保留内部围栏\");\n}\n```\n\n",
            "第三段总结：多段正文与换行结构完全一致。\n```\n",
        ];
        let mut ok_sse = String::new();
        for piece in ok_chunks {
            ok_sse.push_str(&sse_delta_event(piece));
        }
        ok_sse.push_str(sse_done_event());

        // 刻意在 UTF-8 多字节字符与 emoji 中间按 1~5 字节切片
        let ok_script = SseScript::new().push_split_str(
            &ok_sse,
            &[1, 2, 1, 3, 2, 1, 4, 1, 2, 5, 1, 1],
            Duration::ZERO,
        );
        let ok_server =
            MockSseServer::start(ok_script).expect("start P1-22 case 1 MockSseServer");

        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );
        let ok_cfg = make_ai_config(format!("http://{}", ok_server.addr()), 2_000, "replay-safe");
        keychain
            .seed_configured_account_with_endpoint("replay-safe", &ok_cfg.base_url)
            .expect("bind P1-22 case 1 endpoint");
        let mut ok_frames = Vec::new();
        let ok_gen = stream_commit_message(
            &ok_cfg,
            &id_ok,
            &ctx_ok,
            &keychain,
            AiCancelHandle::new(),
            state_ver_ok,
            |frame| ok_frames.push(frame),
        )
        .await
        .expect("P1-22 case 1 must complete cleanly");

        assert_eq!(
            ok_gen.parsed.subject,
            case_ok["expected"]["subject"]
                .as_str()
                .expect("expected.subject")
        );
        assert_eq!(
            ok_gen.parsed.body,
            case_ok["expected"]["body"].as_str().expect("expected.body")
        );
        let ok_wire_val = serde_json::to_value(&ok_frames).expect("serialize case 1 frames");
        assert_eq!(
            ok_wire_val, case_ok["frames"],
            "real stream_commit_message frames must match 10d-ai-stream-replay.json case 1 field-for-field"
        );
        let _ = assert_stream_frames_wire_contract(
            &ok_frames,
            &id_ok.request_id,
            &id_ok.operation_id,
            "completed",
        );

        // ==================== Case 2: midstream-cancelled ====================
        let case_cancel = &cases[1];
        assert_eq!(case_cancel["id"], json!("midstream-cancelled"));
        let (id_cancel, state_ver_cancel) = extract_identity(case_cancel);
        let ctx_cancel = make_replay_context(id_cancel.index_version);

        let cancel_script = SseScript::new()
            .push_chunk_str(
                &sse_delta_event("feat(ai): 流式生成前半段内容\n"),
                Duration::ZERO,
            )
            .with_hang_after_chunks(true);
        let cancel_server =
            MockSseServer::start(cancel_script).expect("start P1-22 case 2 MockSseServer");

        let cancel_cfg = make_ai_config(
            format!("http://{}", cancel_server.addr()),
            5_000,
            "replay-safe",
        );
        keychain
            .seed_configured_account_with_endpoint("replay-safe", &cancel_cfg.base_url)
            .expect("bind P1-22 case 2 endpoint");
        let cancel_handle = AiCancelHandle::new();
        let cancel_in_cb = cancel_handle.clone();
        let mut cancel_frames = Vec::new();
        let cancel_err = stream_commit_message(
            &cancel_cfg,
            &id_cancel,
            &ctx_cancel,
            &keychain,
            cancel_handle.clone(),
            state_ver_cancel,
            |frame| {
                let is_delta = matches!(frame, IpcStreamFrame::Delta { .. });
                cancel_frames.push(frame);
                if is_delta {
                    cancel_in_cb.cancel();
                }
            },
        )
        .await
        .expect_err("P1-22 case 2 must return Cancelled");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert_mock_server_client_disconnected(&cancel_server, 0, "P1-22 midstream-cancelled");

        let cancel_wire_val =
            serde_json::to_value(&cancel_frames).expect("serialize case 2 frames");
        assert_eq!(
            cancel_wire_val, case_cancel["frames"],
            "real stream_commit_message frames must match 10d-ai-stream-replay.json case 2 field-for-field"
        );
        let _ = assert_stream_frames_wire_contract(
            &cancel_frames,
            &id_cancel.request_id,
            &id_cancel.operation_id,
            "cancelled",
        );

        // ==================== Case 3: cross-chunk-secret-leak-blocked ====================
        let case_leak = &cases[2];
        assert_eq!(case_leak["id"], json!("cross-chunk-secret-leak-blocked"));
        let (id_leak, state_ver_leak) = extract_identity(case_leak);
        let ctx_leak = make_replay_context(id_leak.index_version);

        let leak_secret = case_leak["forbiddenSubstrings"][0]
            .as_str()
            .expect("case 3 forbiddenSubstrings[0]");
        assert_eq!(leak_secret, "sk-replay-cross-chunk-secret-77665544");
        backend.seed("replay-leak", leak_secret);

        let (secret_head, secret_tail) = leak_secret.split_at(16);
        let leak_sse = format!(
            "{}{}{}",
            sse_delta_event("feat(ai): 安全前置分片，不含任何敏感凭据。\n"),
            sse_delta_event(secret_head),
            sse_delta_event(&format!("{secret_tail}\n")),
        );
        let leak_script = SseScript::new()
            .push_chunk_str(&leak_sse, Duration::ZERO)
            .with_hang_after_chunks(true);
        let leak_server =
            MockSseServer::start(leak_script).expect("start P1-22 case 3 MockSseServer");

        let leak_cfg = make_ai_config(
            format!("http://{}", leak_server.addr()),
            5_000,
            "replay-leak",
        );
        keychain
            .seed_configured_account_with_endpoint("replay-leak", &leak_cfg.base_url)
            .expect("bind P1-22 case 3 endpoint");
        let mut leak_frames = Vec::new();
        let leak_err = stream_commit_message(
            &leak_cfg,
            &id_leak,
            &ctx_leak,
            &keychain,
            AiCancelHandle::new(),
            state_ver_leak,
            |frame| leak_frames.push(frame),
        )
        .await
        .expect_err("P1-22 case 3 must block cross-chunk secret leak");
        assert_eq!(leak_err.code, AppErrorCode::IoError);
        assert_eq!(
            serde_json::to_value(leak_err.code).expect("serialize error code"),
            case_leak["expected"]["errorCode"]
        );
        assert_mock_server_client_disconnected(
            &leak_server,
            0,
            "P1-22 cross-chunk-secret-leak-blocked",
        );

        let leak_wire_val = serde_json::to_value(&leak_frames).expect("serialize case 3 frames");
        assert_eq!(
            leak_wire_val, case_leak["frames"],
            "real stream_commit_message frames must match 10d-ai-stream-replay.json case 3 field-for-field"
        );
        let leak_frames_json =
            serde_json::to_string(&leak_frames).expect("serialize case 3 frames text");
        let leak_err_json = serde_json::to_string(&leak_err).expect("serialize case 3 error text");
        assert!(!leak_frames_json.contains(leak_secret));
        assert!(!leak_err_json.contains(leak_secret));
        assert!(!leak_frames_json.contains(secret_head));
        let _ = assert_stream_frames_wire_contract(
            &leak_frames,
            &id_leak.request_id,
            &id_leak.operation_id,
            "failed",
        );
    });
}

#[test]
fn wave_10d3_p1_23_a10_real_repo_context_to_sse_request_messages() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state);

        let ok_sse = format!(
            "{}{}",
            sse_delta_event("feat(a10): generated from real repo context\n"),
            sse_done_event()
        );
        let sse_server = MockSseServer::start_sequence(
            (0..4)
                .map(|_| SseScript::new().push_chunk_str(&ok_sse, Duration::ZERO))
                .collect(),
        )
        .expect("start P1-23 MockSseServer");

        let backend = Arc::new(InMemoryKeychainBackend::new());
        backend.seed("a10-real-context", "sk-wave10d-p123-key-1234567890");
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );
        keychain
            .seed_configured_account_with_endpoint(
                "a10-real-context",
                &format!("http://{}", sse_server.addr()),
            )
            .expect("bind P1-23 mock SSE endpoint");

        // ==================== 1. Unborn 仓库：EMPTY_TREE 基线、Amend 拒收与零未暂存哨兵泄露 ====================
        let unborn_repo = FixtureRepo::empty_unborn(10_430);
        isolate_local_commit_config(&unborn_repo);
        unborn_repo
            .try_write_repo_file(
                "src/init.rs",
                b"pub const STAGED_UNBORN_MARKER: &str = \"unborn_staged_ok\";\n",
            )
            .expect("write staged unborn file");
        run_fixture_git_ok(&unborn_repo, &["add", "src/init.rs"]);

        // 写入同路径未暂存修改与未跟踪哨兵文件，严禁进入上下文或 HTTP messages
        unborn_repo
            .try_write_repo_file(
                "src/init.rs",
                b"pub const UNSTAGED_PARTIAL_UNBORN_SENTINEL: &str = \"do_not_leak\";\n",
            )
            .expect("write unstaged worktree edit in unborn repo");
        unborn_repo
            .try_write_repo_file(
                "untracked_unborn.txt",
                b"UNSTAGED_UNTRACKED_UNBORN_SENTINEL\n",
            )
            .expect("write untracked sentinel in unborn repo");

        let (unborn_handle, unborn_snap) = manager
            .open_repo_handle(unborn_repo.path(), None)
            .await
            .expect("open unborn repo");
        let unborn_fixed = unborn_handle.latest_fixed_index_snapshot();

        let unborn_amend_err = build_ai_commit_context(
            &unborn_handle,
            &unborn_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect_err("Amend mode on Unborn HEAD must fail with InvalidInput");
        assert_eq!(unborn_amend_err.code, AppErrorCode::InvalidInput);

        let unborn_ctx = build_ai_commit_context(
            &unborn_handle,
            &unborn_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget: 12_000,
                include_recent_titles: true,
                recent_title_limit: 5,
            },
            None,
        )
        .await
        .expect("build Unborn AI context must succeed");
        assert_eq!(unborn_ctx.commit_mode, AiCommitMode::Normal);
        assert_eq!(unborn_ctx.base_ref_label, "EMPTY_TREE");
        assert!(unborn_ctx.recent_commit_titles.is_empty());

        let mut unborn_cfg = make_ai_config(
            format!("http://{}", sse_server.addr()),
            2_000,
            "a10-real-context",
        );
        unborn_cfg.system_prompt = "SYSTEM_PROMPT_A10_UNBORN".to_string();
        let unborn_id = AiStreamIdentity {
            request_id: "req-p123-unborn".to_string(),
            operation_id: "op-p123-unborn".to_string(),
            repo_id: unborn_snap.repo_id.clone(),
            index_version: unborn_fixed.index_version,
            draft_revision: 1,
        };
        let _ = stream_commit_message(
            &unborn_cfg,
            &unborn_id,
            &unborn_ctx,
            &keychain,
            AiCancelHandle::new(),
            unborn_snap.state_version,
            |_| {},
        )
        .await
        .expect("Unborn context SSE request must succeed");

        // ==================== 2. Normal 仓库：空暂存拒收、近期标题开关、预算裁剪、Amend 与零未暂存哨兵泄露 ====================
        let normal_repo = FixtureRepo::normal_repo(10_431);
        isolate_local_commit_config(&normal_repo);

        normal_repo
            .try_write_repo_file("alpha.rs", b"pub fn alpha_history() {}\n")
            .expect("write alpha.rs");
        run_fixture_git_ok(&normal_repo, &["add", "alpha.rs"]);
        run_fixture_git_ok(
            &normal_repo,
            &["commit", "-m", "feat(core): recent title alpha 101"],
        );

        normal_repo
            .try_write_repo_file(
                "beta_amend_source.rs",
                b"pub const AMEND_PREV_COMMIT_MARKER: u32 = 202;\n",
            )
            .expect("write beta_amend_source.rs");
        run_fixture_git_ok(&normal_repo, &["add", "beta_amend_source.rs"]);
        run_fixture_git_ok(
            &normal_repo,
            &["commit", "-m", "fix(ui): recent title beta 202"],
        );

        // 2a. 空暂存区（仅有未暂存文件）：构建上下文直接返回 InvalidInput，零 HTTP 请求
        normal_repo
            .try_write_repo_file(
                "unstaged_empty_stage.txt",
                b"UNSTAGED_SENTINEL_EMPTY_STAGE\n",
            )
            .expect("write unstaged_empty_stage.txt");
        let (normal_handle, _empty_snap) = manager
            .open_repo_handle(normal_repo.path(), None)
            .await
            .expect("open normal repo");
        let empty_fixed = normal_handle.latest_fixed_index_snapshot();
        let empty_err = build_ai_commit_context(
            &normal_handle,
            &empty_fixed,
            AiContextOptions::default(),
            None,
        )
        .await
        .expect_err("empty staged area must fail with InvalidInput");
        assert_eq!(empty_err.code, AppErrorCode::InvalidInput);
        assert_eq!(sse_server.recorded_requests().len(), 1);

        // 2b. 暂存业务改动与大文本以验证预算限制，同时保留工作区未暂存哨兵
        normal_repo
            .try_write_repo_file(
                "src/feature.rs",
                b"pub const STAGED_NORMAL_MARKER_ALPHA: &str = \"staged_v1\";\n",
            )
            .expect("write staged feature.rs");
        let mut bulk_content = String::new();
        for i in 0..160 {
            let _ = writeln!(
                bulk_content,
                "bulk_staged_row_{i:03}_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
            );
        }
        normal_repo
            .try_write_repo_file("src/bulk.txt", bulk_content.as_bytes())
            .expect("write staged bulk.txt");
        run_fixture_git_ok(&normal_repo, &["add", "src/feature.rs", "src/bulk.txt"]);

        normal_repo
            .try_write_repo_file(
                "src/feature.rs",
                b"pub const UNSTAGED_WORKTREE_SENTINEL_999: &str = \"secret\";\n",
            )
            .expect("write unstaged edit on feature.rs");
        normal_repo
            .try_write_repo_file(
                "scratch_untracked.txt",
                b"UNSTAGED_UNTRACKED_SENTINEL_888\n",
            )
            .expect("write untracked sentinel");

        let normal_snap = normal_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh normal repo snapshot");
        let normal_fixed = normal_handle.latest_fixed_index_snapshot();

        // 请求 #1：Normal 模式 + 关闭近期提交标题
        let normal_off_ctx = build_ai_commit_context(
            &normal_handle,
            &normal_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget: 12_000,
                include_recent_titles: false,
                recent_title_limit: 5,
            },
            None,
        )
        .await
        .expect("build Normal(recent=off) context");
        assert!(normal_off_ctx.recent_commit_titles.is_empty());

        let mut normal_off_cfg = make_ai_config(
            format!("http://{}", sse_server.addr()),
            2_000,
            "a10-real-context",
        );
        normal_off_cfg.system_prompt = "SYSTEM_PROMPT_A10_NORMAL_OFF".to_string();
        let _ = stream_commit_message(
            &normal_off_cfg,
            &AiStreamIdentity {
                request_id: "req-p123-normal-off".to_string(),
                operation_id: "op-p123-normal-off".to_string(),
                repo_id: normal_snap.repo_id.clone(),
                index_version: normal_fixed.index_version,
                draft_revision: 1,
            },
            &normal_off_ctx,
            &keychain,
            AiCancelHandle::new(),
            normal_snap.state_version,
            |_| {},
        )
        .await
        .expect("Normal(recent=off) SSE request must succeed");

        // 请求 #2：Normal 模式 + 开启近期提交标题 + 严格预算上限（900 chars）
        let tight_budget = 900usize;
        let normal_budget_ctx = build_ai_commit_context(
            &normal_handle,
            &normal_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget: tight_budget,
                include_recent_titles: true,
                recent_title_limit: 2,
            },
            None,
        )
        .await
        .expect("build Normal(recent=on, budget=900) context");
        assert!(normal_budget_ctx.truncated);
        assert!(normal_budget_ctx.total_chars <= tight_budget);
        assert!(normal_budget_ctx.prompt_text.chars().count() <= tight_budget);
        assert_eq!(normal_budget_ctx.recent_commit_titles.len(), 2);

        let mut normal_budget_cfg = make_ai_config(
            format!("http://{}", sse_server.addr()),
            2_000,
            "a10-real-context",
        );
        normal_budget_cfg.system_prompt = "SYSTEM_PROMPT_A10_BUDGET_ON".to_string();
        let _ = stream_commit_message(
            &normal_budget_cfg,
            &AiStreamIdentity {
                request_id: "req-p123-normal-budget".to_string(),
                operation_id: "op-p123-normal-budget".to_string(),
                repo_id: normal_snap.repo_id.clone(),
                index_version: normal_fixed.index_version,
                draft_revision: 2,
            },
            &normal_budget_ctx,
            &keychain,
            AiCancelHandle::new(),
            normal_snap.state_version,
            |_| {},
        )
        .await
        .expect("Normal(recent=on, budget=900) SSE request must succeed");

        // 请求 #3：Amend 模式（以 HEAD^1 为基线，合并上一次提交与当前暂存改动）
        let amend_ctx = build_ai_commit_context(
            &normal_handle,
            &normal_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                char_budget: 12_000,
                include_recent_titles: false,
                recent_title_limit: 5,
            },
            None,
        )
        .await
        .expect("build Amend context");
        assert_eq!(amend_ctx.commit_mode, AiCommitMode::Amend);
        assert_eq!(amend_ctx.base_ref_label, "HEAD^1");

        let mut amend_cfg = make_ai_config(
            format!("http://{}", sse_server.addr()),
            2_000,
            "a10-real-context",
        );
        amend_cfg.system_prompt = "SYSTEM_PROMPT_A10_AMEND".to_string();
        let _ = stream_commit_message(
            &amend_cfg,
            &AiStreamIdentity {
                request_id: "req-p123-amend".to_string(),
                operation_id: "op-p123-amend".to_string(),
                repo_id: normal_snap.repo_id.clone(),
                index_version: normal_fixed.index_version,
                draft_revision: 3,
            },
            &amend_ctx,
            &keychain,
            AiCancelHandle::new(),
            normal_snap.state_version,
            |_| {},
        )
        .await
        .expect("Amend SSE request must succeed");

        // ==================== 3. 逐条解析真实捕获的 HTTP JSON `messages` 字段 ====================
        let recorded = sse_server.recorded_requests();
        assert_eq!(recorded.len(), 4);

        let parse_messages = |req_idx: usize| -> (String, String) {
            let body: Value = serde_json::from_str(&recorded[req_idx].body_utf8())
                .expect("captured HTTP request body must be valid JSON");
            assert_eq!(body["stream"], json!(true));
            let msgs = body["messages"]
                .as_array()
                .expect("request payload must contain messages array");
            assert_eq!(msgs.len(), 2);
            assert_eq!(msgs[0]["role"], json!("system"));
            assert_eq!(msgs[1]["role"], json!("user"));
            (
                msgs[0]["content"]
                    .as_str()
                    .expect("system message content")
                    .to_string(),
                msgs[1]["content"]
                    .as_str()
                    .expect("user message content")
                    .to_string(),
            )
        };

        // 核对 #0 Unborn
        let (sys0, user0) = parse_messages(0);
        assert_eq!(sys0, "SYSTEM_PROMPT_A10_UNBORN");
        assert_eq!(user0, unborn_ctx.prompt_text);
        assert!(user0.contains("EMPTY_TREE"));
        assert!(user0.contains("src/init.rs"));
        assert!(user0.contains("STAGED_UNBORN_MARKER"));
        assert!(!user0.contains("UNSTAGED_PARTIAL_UNBORN_SENTINEL"));
        assert!(!user0.contains("UNSTAGED_UNTRACKED_UNBORN_SENTINEL"));

        // 核对 #1 Normal (recent=off)
        let (sys1, user1) = parse_messages(1);
        assert_eq!(sys1, "SYSTEM_PROMPT_A10_NORMAL_OFF");
        assert_eq!(user1, normal_off_ctx.prompt_text);
        assert!(user1.contains("Mode: normal"));
        assert!(user1.contains("src/feature.rs"));
        assert!(user1.contains("STAGED_NORMAL_MARKER_ALPHA"));
        assert!(!user1.contains("## Recent Commit Titles"));
        assert!(!user1.contains("recent title alpha 101"));
        assert!(!user1.contains("recent title beta 202"));

        // 核对 #2 Normal (recent=on + budget=900)
        let (sys2, user2) = parse_messages(2);
        assert_eq!(sys2, "SYSTEM_PROMPT_A10_BUDGET_ON");
        assert_eq!(user2, normal_budget_ctx.prompt_text);
        assert!(
            user2.chars().count() <= tight_budget,
            "captured HTTP user message exceeded char_budget {tight_budget}: {}",
            user2.chars().count()
        );
        assert!(user2.contains("## Recent Commit Titles"));
        assert!(user2.contains("fix(ui): recent title beta 202"));
        assert!(user2.contains("feat(core): recent title alpha 101"));

        // 核对 #3 Amend
        let (sys3, user3) = parse_messages(3);
        assert_eq!(sys3, "SYSTEM_PROMPT_A10_AMEND");
        assert_eq!(user3, amend_ctx.prompt_text);
        assert!(user3.contains("Mode: amend"));
        assert!(user3.contains("HEAD^1"));
        assert!(user3.contains("beta_amend_source.rs"));
        assert!(user3.contains("AMEND_PREV_COMMIT_MARKER"));
        assert!(user3.contains("STAGED_NORMAL_MARKER_ALPHA"));

        // 全部 Normal / Budget / Amend 请求严格零未暂存哨兵泄露
        for user_msg in [&user1, &user2, &user3] {
            for sentinel in [
                "UNSTAGED_SENTINEL_EMPTY_STAGE",
                "UNSTAGED_WORKTREE_SENTINEL_999",
                "UNSTAGED_UNTRACKED_SENTINEL_888",
            ] {
                assert!(
                    !user_msg.contains(sentinel),
                    "unstaged sentinel '{sentinel}' leaked into SSE request messages"
                );
            }
        }
    });
}

#[test]
fn wave_10d3_ai_client_hardening_secret_guard_protocol_and_races() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let context = sample_ai_commit_context();

        // ==================== 1. P0-02：HTTP 200 跨两个连续 Delta 拆分回传当前 API Key（含非 sk- 形态） ====================
        let opaque_key = "opaque-live-key-split-across-chunks-8899";
        let (opaque_part1, opaque_part2) = opaque_key.split_at(22);

        let p002_backend = Arc::new(InMemoryKeychainBackend::new());
        p002_backend.seed("acct-p002", opaque_key);
        let p002_keychain = KeychainManager::with_backend(
            Arc::clone(&p002_backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );

        let p002_sse = format!(
            "{}{}{}",
            sse_delta_event("feat(sec): safe leading line\n"),
            sse_delta_event(opaque_part1),
            sse_delta_event(&format!("{opaque_part2} trailing\n")),
        );
        let p002_server = MockSseServer::start(
            SseScript::new()
                .push_chunk_str(&p002_sse, Duration::ZERO)
                .with_hang_after_chunks(true),
        )
        .expect("start P0-02 MockSseServer");

        let p002_cfg = make_ai_config(
            format!("http://{}", p002_server.addr()),
            5_000,
            "acct-p002",
        );
        p002_keychain
            .seed_configured_account_with_endpoint("acct-p002", &p002_cfg.base_url)
            .expect("bind P0-02 mock SSE endpoint");
        let p002_id = make_ai_identity("req-p002-split-key", "op-p002-split-key");
        let mut p002_frames = Vec::new();
        let p002_err = stream_commit_message(
            &p002_cfg,
            &p002_id,
            &context,
            &p002_keychain,
            AiCancelHandle::new(),
            51,
            |frame| p002_frames.push(frame),
        )
        .await
        .expect_err("cross-chunk API key echo in HTTP 200 SSE must fail");
        assert_eq!(p002_err.code, AppErrorCode::IoError);
        assert_eq!(
            p002_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str),
            Some("secret_leak_blocked")
        );
        assert_mock_server_client_disconnected(
            &p002_server,
            0,
            "P0-02 cross-chunk opaque secret leak",
        );

        let _ = assert_stream_frames_wire_contract(
            &p002_frames,
            "req-p002-split-key",
            "op-p002-split-key",
            "failed",
        );
        let p002_delta_concat: String = p002_frames
            .iter()
            .filter_map(|f| match f {
                IpcStreamFrame::Delta { chunk, .. } => Some(chunk.as_str()),
                _ => None,
            })
            .collect();
        let p002_frames_json =
            serde_json::to_string(&p002_frames).expect("serialize p002 frames");
        let p002_err_json = serde_json::to_string(&p002_err).expect("serialize p002 error");
        assert!(!p002_delta_concat.contains(opaque_key));
        assert!(!p002_delta_concat.contains(opaque_part1));
        assert!(!p002_frames_json.contains(opaque_key));
        assert!(!p002_err_json.contains(opaque_key));

        // ==================== 2. P1-02：非回环 http:// 与不安全 URL 默认被拒绝（零 Keychain 读取） ====================
        for rejected_url in [
            "http://api.example.com/v1",
            "http://192.168.1.50:8080/v1",
            "https://api.example.com/v1?api_key=leak",
            "https://api.example.com/v1#frag",
            "https://user:pass@api.example.com/v1",
            "https://api.{a,b}.example.com/v1",
            "http://127.0.0.1:0/v1",
        ] {
            let err = normalize_chat_completions_url(rejected_url)
                .expect_err("insecure or malformed URL must be rejected by default");
            assert_eq!(
                err.code,
                AppErrorCode::InvalidInput,
                "URL '{rejected_url}' must fail with InvalidInput, got {err:?}"
            );
        }

        let p102_backend = Arc::new(InMemoryKeychainBackend::new());
        p102_backend.seed("acct-p102", "sk-p102-never-read-12345678");
        let p102_keychain = KeychainManager::with_backend(
            Arc::clone(&p102_backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );

        let mut remote_http_cfg = make_ai_config(
            "http://remote.example.invalid/v1".to_string(),
            2_000,
            "acct-p102",
        );
        let p102_id = make_ai_identity("req-p102-remote-http", "op-p102-remote-http");
        let mut p102_frames = Vec::new();
        let p102_err = stream_commit_message(
            &remote_http_cfg,
            &p102_id,
            &context,
            &p102_keychain,
            AiCancelHandle::new(),
            52,
            |frame| p102_frames.push(frame),
        )
        .await
        .expect_err("non-loopback http:// must be rejected when allow_insecure_remote_http=false");
        assert_eq!(p102_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            p102_backend.get_calls(),
            0,
            "rejected non-loopback http:// must perform 0 keychain reads"
        );
        assert_eq!(p102_frames.len(), 1);
        let _ = assert_stream_frames_wire_contract(
            &p102_frames,
            "req-p102-remote-http",
            "op-p102-remote-http",
            "failed",
        );

        remote_http_cfg.allow_insecure_remote_http = true;
        remote_http_cfg
            .validate()
            .expect("explicit allow_insecure_remote_http=true must pass config.validate()");

        // ==================== 3. P1-15：index_version 错配 -> 零 Keychain 读取、零 HTTP 请求、唯一 Failed ====================
        let p115_backend = Arc::new(InMemoryKeychainBackend::new());
        p115_backend.seed("acct-p115", "sk-p115-never-read-12345678");
        let p115_keychain = KeychainManager::with_backend(
            Arc::clone(&p115_backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );
        let p115_server = MockSseServer::start(
            SseScript::new().push_chunk_str(&sse_delta_event("never reached"), Duration::ZERO),
        )
        .expect("start P1-15 MockSseServer");

        let p115_cfg = make_ai_config(
            format!("http://{}", p115_server.addr()),
            2_000,
            "acct-p115",
        );
        let mut mismatched_id = make_ai_identity("req-p115-stale", "op-p115-stale");
        mismatched_id.index_version = context.index_version + 10;
        let mut p115_frames = Vec::new();
        let p115_err = stream_commit_message(
            &p115_cfg,
            &mismatched_id,
            &context,
            &p115_keychain,
            AiCancelHandle::new(),
            77,
            |frame| p115_frames.push(frame),
        )
        .await
        .expect_err("mismatched index_version must fail with StaleState");
        assert_eq!(p115_err.code, AppErrorCode::StaleState);
        assert_eq!(p115_err.latest_state_version, Some(77));
        assert_eq!(p115_err.latest_index_version, Some(context.index_version));
        assert_eq!(p115_backend.get_calls(), 0);
        assert!(p115_server.recorded_requests().is_empty());
        assert_eq!(p115_frames.len(), 1);
        let _ = assert_stream_frames_wire_contract(
            &p115_frames,
            "req-p115-stale",
            "op-p115-stale",
            "failed",
        );

        // ==================== 4. P1-16：截断 Content-Length、缺失 chunked 0 终结块与 HTTP 200 空正文均返回 Failed ====================
        let p116_backend = Arc::new(InMemoryKeychainBackend::new());
        p116_backend.seed("acct-p116", "sk-p116-protocol-check-12345678");
        let p116_keychain = KeychainManager::with_backend(
            Arc::clone(&p116_backend) as Arc<dyn KeychainBackend>,
            Duration::from_secs(300),
        );

        let trunc_cl_body = format!(
            "{}{}",
            sse_delta_event("feat: truncated content length\n"),
            sse_done_event()
        );
        let missing_zero_chunk_inner = format!(
            "{}{}",
            sse_delta_event("feat: missing zero chunk terminator\n"),
            sse_done_event()
        );
        let missing_zero_chunk_wire = format!(
            "{:x}\r\n{}\r\n",
            missing_zero_chunk_inner.len(),
            missing_zero_chunk_inner
        );

        let p116_server = MockSseServer::start_sequence(vec![
            SseScript::new()
                .with_header("Content-Length", "1000")
                .push_chunk_str(&trunc_cl_body, Duration::ZERO),
            SseScript::new()
                .with_header("Transfer-Encoding", "chunked")
                .push_chunk_str(&missing_zero_chunk_wire, Duration::ZERO),
            SseScript::new().with_header("Content-Length", "0"),
        ])
        .expect("start P1-16 MockSseServer");

        let p116_cfg = make_ai_config(
            format!("http://{}", p116_server.addr()),
            2_000,
            "acct-p116",
        );
        p116_keychain
            .seed_configured_account_with_endpoint("acct-p116", &p116_cfg.base_url)
            .expect("bind P1-16 mock SSE endpoint");
        for case_label in ["truncated-cl", "missing-chunked-zero", "empty-200-body"] {
            let req_id = format!("req-p116-{case_label}");
            let op_id = format!("op-p116-{case_label}");
            let id = make_ai_identity(&req_id, &op_id);
            let mut frames = Vec::new();
            let err = stream_commit_message(
                &p116_cfg,
                &id,
                &context,
                &p116_keychain,
                AiCancelHandle::new(),
                60,
                |frame| frames.push(frame),
            )
            .await
            .expect_err("P1-16 incomplete or empty response must fail");
            assert_eq!(
                err.code,
                AppErrorCode::IoError,
                "P1-16 case '{case_label}' must fail with IoError, got {err:?}"
            );
            let _ = assert_stream_frames_wire_contract(&frames, &req_id, &op_id, "failed");
        }

        // ==================== 5. P1-17：同一事件 data 在前 event: error 在后触发错误 + 独立 CR 行结束 ====================
        let p117_payload = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"MUST_NOT_EMIT_BEFORE_ERROR\"}}]}\n",
            "event: error\n",
            "\n"
        );
        let p117_server = MockSseServer::start(
            SseScript::new().push_chunk_str(p117_payload, Duration::ZERO),
        )
        .expect("start P1-17 MockSseServer");

        let p117_cfg = make_ai_config(
            format!("http://{}", p117_server.addr()),
            2_000,
            "acct-p116",
        );
        p116_keychain
            .seed_configured_account_with_endpoint("acct-p116", &p117_cfg.base_url)
            .expect("bind P1-17 mock SSE endpoint");
        let p117_id = make_ai_identity("req-p117-data-before-error", "op-p117-data-before-error");
        let mut p117_frames = Vec::new();
        let p117_err = stream_commit_message(
            &p117_cfg,
            &p117_id,
            &context,
            &p116_keychain,
            AiCancelHandle::new(),
            61,
            |frame| p117_frames.push(frame),
        )
        .await
        .expect_err("SSE event with data before event: error must fail");
        assert_eq!(p117_err.code, AppErrorCode::IoError);
        assert_eq!(
            p117_frames.len(),
            1,
            "data-before-error event must emit 0 Delta frames and strictly 1 Failed frame, got {p117_frames:?}"
        );
        let p117_wire =
            serde_json::to_string(&p117_frames).expect("serialize P1-17 frames");
        assert!(!p117_wire.contains("MUST_NOT_EMIT_BEFORE_ERROR"));
        let _ = assert_stream_frames_wire_contract(
            &p117_frames,
            "req-p117-data-before-error",
            "op-p117-data-before-error",
            "failed",
        );

        // 同时验证 WHATWG 独立 CR 行结束支持
        let mut cr_decoder = SseIncrementalDecoder::new();
        let cr_stream = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"feat: cr-only line ending\"}}]}\r\r",
            "data: [DONE]\r\r"
        );
        let mut cr_out = String::new();
        for &byte in cr_stream.as_bytes() {
            for piece in cr_decoder
                .feed_bytes(&[byte])
                .expect("CR-only byte feed must succeed")
            {
                cr_out.push_str(&piece);
            }
        }
        assert!(cr_decoder.is_done());
        assert_eq!(cr_out, "feat: cr-only line ending");

        // ==================== 6. P1-19：末帧竞争（取消与完成）严格产生唯一确定终态 ====================
        // 6a. 确定性末帧竞争：同包包含最终 Delta + [DONE]，在 Delta 回调瞬间触发取消 -> 唯一 Cancelled 终态
        let det_race_sse = format!(
            "{}{}",
            sse_delta_event("feat(race): final delta collides with cancel\n"),
            sse_done_event()
        );
        let det_race_server = MockSseServer::start(
            SseScript::new().push_chunk_str(&det_race_sse, Duration::ZERO),
        )
        .expect("start deterministic P1-19 MockSseServer");

        let det_race_cfg = make_ai_config(
            format!("http://{}", det_race_server.addr()),
            2_000,
            "acct-p116",
        );
        p116_keychain
            .seed_configured_account_with_endpoint("acct-p116", &det_race_cfg.base_url)
            .expect("bind P1-19 deterministic mock SSE endpoint");
        let det_race_id = make_ai_identity("req-p119-det", "op-p119-det");
        let det_cancel = AiCancelHandle::new();
        let det_cancel_cb = det_cancel.clone();
        let mut det_frames = Vec::new();
        let det_err = stream_commit_message(
            &det_race_cfg,
            &det_race_id,
            &context,
            &p116_keychain,
            det_cancel.clone(),
            62,
            |frame| {
                let is_delta = matches!(frame, IpcStreamFrame::Delta { .. });
                det_frames.push(frame);
                if is_delta {
                    det_cancel_cb.cancel();
                }
            },
        )
        .await
        .expect_err("cancelling on final Delta must yield Cancelled");
        assert_eq!(det_err.code, AppErrorCode::Cancelled);
        assert!(det_cancel.is_cancelled());
        assert_eq!(det_frames.len(), 2);
        let _ = assert_stream_frames_wire_contract(
            &det_frames,
            "req-p119-det",
            "op-p119-det",
            "cancelled",
        );

        // 6b. 15 轮并发末帧竞争：完成路径与并发 `try_cancel()` 竞争原子裁决，每轮必产且仅产 1 帧确定终态
        let race_rounds = 15usize;
        let conc_sse = format!(
            "{}{}",
            sse_delta_event("feat(race): concurrent terminal arbitration\n"),
            sse_done_event()
        );
        let conc_server = MockSseServer::start_sequence(
            (0..race_rounds)
                .map(|_| SseScript::new().push_chunk_str(&conc_sse, Duration::ZERO))
                .collect(),
        )
        .expect("start concurrent P1-19 MockSseServer");

        let conc_cfg = make_ai_config(
            format!("http://{}", conc_server.addr()),
            2_000,
            "acct-p116",
        );
        p116_keychain
            .seed_configured_account_with_endpoint("acct-p116", &conc_cfg.base_url)
            .expect("bind P1-19 concurrent mock SSE endpoint");
        for round in 0..race_rounds {
            let req_id = format!("req-p119-conc-{round}");
            let op_id = format!("op-p119-conc-{round}");
            let id = make_ai_identity(&req_id, &op_id);
            let cancel = AiCancelHandle::new();
            let cancel_racer = cancel.clone();
            let delay_ms = (round % 5) as u64;
            let racer = tokio::spawn(async move {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                cancel_racer.try_cancel()
            });

            let mut frames = Vec::new();
            let outcome = stream_commit_message(
                &conc_cfg,
                &id,
                &context,
                &p116_keychain,
                cancel.clone(),
                63 + round as u64,
                |frame| frames.push(frame),
            )
            .await;
            let _cancel_won_call = racer.await.expect("join concurrent P1-19 racer");

            let terminal_count = frames
                .iter()
                .filter(|f| {
                    matches!(
                        f,
                        IpcStreamFrame::Completed { .. }
                            | IpcStreamFrame::Cancelled { .. }
                            | IpcStreamFrame::Failed { .. }
                    )
                })
                .count();
            assert_eq!(
                terminal_count, 1,
                "P1-19 round {round} must emit strictly one terminal frame, got {frames:?}"
            );

            match outcome {
                Ok(generation) => {
                    assert!(!cancel.is_cancelled());
                    assert!(
                        !cancel.try_cancel(),
                        "late try_cancel() after Completed must return false"
                    );
                    assert_eq!(frames.last(), Some(&generation.terminal_frame));
                    let _ = assert_stream_frames_wire_contract(
                        &frames,
                        &req_id,
                        &op_id,
                        "completed",
                    );
                }
                Err(err) => {
                    assert_eq!(
                        err.code,
                        AppErrorCode::Cancelled,
                        "P1-19 round {round} non-Ok outcome must be Cancelled, got {err:?}"
                    );
                    assert!(cancel.is_cancelled());
                    let _ = assert_stream_frames_wire_contract(
                        &frames,
                        &req_id,
                        &op_id,
                        "cancelled",
                    );
                }
            }
        }
    });
}
