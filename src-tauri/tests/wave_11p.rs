//! 波次 11P 端到端集成测试：
//! 1. `m11-golden.json` 41 项顶层契约（含 `commitDiffRequests`/`commitDiffResponses`/`invalidTrackUpstreamStartPoints`/`openInEditorRequests`/`openInEditorResults`）往返校验与辅助函数验证；
//! 2. `ipc-commands.json`（35 命令）与 `REGISTERED_IPC_COMMANDS` 严格双向空差集校验；
//! 3. 10 个已接入 11A 命令的真实行为/合法性验证、其余 11 个 11B.4/11C.1/11D.3 桩命令 `NotImplemented` 行为、`repo_close` 与全部 R2 P1/P2 契约加固回归测试；
//! 4. 5 类 M1.1 测试夹具（多仓窗口桩、裸远端、双克隆、真实慢速限速整树取消与目录保护、隔离 Git 配置与宿主审计）端到端真跑与干净回收。

mod support;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use support::m11_fixtures::{
    audit_gitconfig_file_readonly, validate_single_normal_target_name, BareRemoteFixture,
    CloneSide, DualCloneFixture, IsolatedGitConfigFixture, MultiRepoWindowStub,
    RealGitCloneProbeOptions, SlowTransportFixture,
};
use turret_lib::ipc::{
    self, is_allowed_repo_identity_git_key, parse_git_clone_progress_chunk,
    validate_checkout_ref_request, validate_clone_request, validate_clone_stream_frame,
    validate_commit_diff_request, validate_fetch_request, validate_history_request,
    validate_pull_request, validate_push_request, validate_repo_identity_update_request,
    validate_sync_request, validate_sync_stream_frame, AmendBaselineRequest, AmendBaselineResponse,
    AppError, AppErrorCode, BookmarkMutationRequest, BookmarkStoreSnapshot, BranchCreateRequest,
    BranchDeleteRequest, BranchOperationResponse, BranchRenameRequest, CheckoutRefRequest,
    CloneCancelRequest, CloneCancelResponse, CloneCleanupStatus, ClonePhase,
    CloneProgressStreamAccumulator, CloneRepoRequest, CloneRepoResponse, CloneStreamFrame,
    CloneTerminalKind, CommitDetailRequest, CommitDetailResponse, CommitHistoryCursor,
    CommitHistoryPage, CommitHistoryRequest, DiffBasis, DiffLineKind, DiffRequest, DiffResponse,
    FetchRequest, GpgSignFieldPatch, GpgSignSetting, InitRepoRequest, InitRepoResponse,
    ListRefsRequest, MergeBranchRequest, OpenInEditorRequest, OpenInEditorResult, PullRequest,
    PullStrategy, PushRequest, RebaseBranchRequest, RefSelectionIntent, RefTreeSnapshot,
    RepoIdentityField, RepoIdentityFieldWriteResult, RepoIdentityGitConfigKey, RepoIdentityPatchOp,
    RepoIdentityRequest, RepoIdentitySnapshot, RepoIdentityUpdateRequest,
    RepoIdentityUpdateResponse, StringFieldPatch, SyncAuthMode, SyncOperationResponse,
    SyncStreamFrame, WindowFocusOutcome, WindowFocusRequest, WindowFocusResponse,
    ALLOWED_REPO_IDENTITY_GIT_KEYS, MAX_COMMIT_HISTORY_LIMIT, MAX_HISTORY_PAGE_LIMIT,
    MAX_JS_SAFE_INT, MIN_EXPECTED_STATE_VERSION,
};
use turret_lib::platform::ExclusiveTempDir;
use turret_lib::{commands, dispatch_ipc_smoke, AppState, REGISTERED_IPC_COMMANDS};

/// 纯标准库 SHA-256 十六进制摘要（用于隔离诱饵 `bookmarks.json` 零变动校验，绝不存储或打印完整书签原文）
fn compute_sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for word in h {
        for byte in word.to_be_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// 隔离诱饵书签文件只读摘要（仅记录存在性、字节长度与 SHA-256 哈希，断言失败时绝不输出原始书签字节）
#[derive(Debug, Clone, PartialEq, Eq)]
struct DecoyBookmarksDigest {
    exists: bool,
    byte_len: usize,
    sha256_hex: Option<String>,
}

fn digest_bookmarks_file(path: &Path) -> DecoyBookmarksDigest {
    match fs::read(path) {
        Ok(bytes) => {
            let byte_len = bytes.len();
            let sha256_hex = Some(compute_sha256_hex(&bytes));
            drop(bytes);
            DecoyBookmarksDigest {
                exists: true,
                byte_len,
                sha256_hex,
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => DecoyBookmarksDigest {
            exists: false,
            byte_len: 0,
            sha256_hex: None,
        },
        Err(err) => panic!(
            "failed reading isolated decoy bookmarks digest at '{}': {err}",
            path.display()
        ),
    }
}

/// 将路径规范化以校验其是否严格落在测试夹具根目录内（允许末端目录尚未创建）
fn canonicalize_path_within_fixture(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut suffix = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        suffix.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent.to_path_buf();
    }
    let mut resolved = fs::canonicalize(&existing).unwrap_or(existing);
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

/// R1-P0-02 / 11A-P0-06 全隔离应用数据与诱饵书签夹具（零真实宿主目录访问、零平台 `#[cfg]`）：
/// 在独立临时夹具根下创建互不相交的 `active-app-data` 与 `decoy-app-data/bookmarks.json`，
/// 仅以长度和 SHA-256 摘要验证诱饵书签未受影响，并断言实际数据目录始终落在夹具根内。
struct IsolatedAppDataFixture {
    _root_guard: ExclusiveTempDir,
    fixture_root: PathBuf,
    active_data_dir: PathBuf,
    decoy_data_dir: PathBuf,
    decoy_bookmarks_path: PathBuf,
    decoy_digest_before: DecoyBookmarksDigest,
}

impl IsolatedAppDataFixture {
    fn new(label: &str) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-11p-iso-{label}"));
        let fixture_root =
            fs::canonicalize(root_guard.path()).unwrap_or_else(|_| root_guard.path().to_path_buf());
        let active_data_dir = fixture_root.join("active-app-data");
        let decoy_data_dir = fixture_root.join("decoy-app-data");
        fs::create_dir_all(&active_data_dir).expect("create isolated active app-data dir");
        fs::create_dir_all(&decoy_data_dir).expect("create isolated decoy app-data dir");

        let decoy_bookmarks_path = decoy_data_dir.join("bookmarks.json");
        let decoy_payload = json!({
            "schemaVersion": 1,
            "folders": [{
                "id": "decoy-folder-11p",
                "name": format!("Decoy Folder ({label})"),
                "parentId": null,
                "sortOrder": 0
            }],
            "bookmarks": [{
                "id": "decoy-bookmark-11p",
                "name": "Decoy Protected Repo",
                "worktreePath": "/decoy/nonexistent/repo",
                "canonicalGitDirPath": "/decoy/nonexistent/repo/.git",
                "folderId": "decoy-folder-11p",
                "sortOrder": 0,
                "addedAtMs": 1_700_000_000_000_u64,
                "summary": null
            }],
            "recents": []
        });
        let decoy_bytes =
            serde_json::to_vec_pretty(&decoy_payload).expect("serialize decoy bookmarks.json");
        fs::write(&decoy_bookmarks_path, &decoy_bytes)
            .expect("write isolated decoy bookmarks.json");
        let decoy_digest_before = digest_bookmarks_file(&decoy_bookmarks_path);
        assert!(decoy_digest_before.exists && decoy_digest_before.byte_len > 0);
        assert_ne!(
            canonicalize_path_within_fixture(&active_data_dir),
            canonicalize_path_within_fixture(&decoy_data_dir),
            "active and decoy app-data directories must remain strictly disjoint"
        );

        Self {
            _root_guard: root_guard,
            fixture_root,
            active_data_dir,
            decoy_data_dir,
            decoy_bookmarks_path,
            decoy_digest_before,
        }
    }

    fn active_data_dir(&self) -> &Path {
        &self.active_data_dir
    }

    /// 构造完全隔离宿主配置的 Git 子进程环境变量集合（RES-R1-P1-04 裁定三：独立 HOME/USERPROFILE/XDG/GIT_CONFIG_* 与固定时间）
    fn isolated_git_envs(&self) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        let iso_root = self.fixture_root.join("isolated-git-env");
        let home_dir = iso_root.join("home");
        let xdg_dir = iso_root.join("xdg");
        let global_cfg = iso_root.join("global.gitconfig");
        let system_cfg = iso_root.join("system.gitconfig");
        fs::create_dir_all(&home_dir).expect("create 11p isolated git home");
        fs::create_dir_all(&xdg_dir).expect("create 11p isolated git xdg");
        if !global_cfg.exists() {
            fs::write(&global_cfg, b"").expect("create 11p isolated global.gitconfig");
        }
        if !system_cfg.exists() {
            fs::write(&system_cfg, b"").expect("create 11p isolated system.gitconfig");
        }
        vec![
            (
                std::ffi::OsString::from("HOME"),
                home_dir.clone().into_os_string(),
            ),
            (
                std::ffi::OsString::from("USERPROFILE"),
                home_dir.into_os_string(),
            ),
            (
                std::ffi::OsString::from("XDG_CONFIG_HOME"),
                xdg_dir.into_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_GLOBAL"),
                global_cfg.into_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_SYSTEM"),
                system_cfg.into_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_NOSYSTEM"),
                std::ffi::OsString::from("1"),
            ),
            (
                std::ffi::OsString::from("GIT_ATTR_NOSYSTEM"),
                std::ffi::OsString::from("1"),
            ),
            (
                std::ffi::OsString::from("GIT_AUTHOR_DATE"),
                std::ffi::OsString::from("1700000000 +0000"),
            ),
            (
                std::ffi::OsString::from("GIT_COMMITTER_DATE"),
                std::ffi::OsString::from("1700000000 +0000"),
            ),
        ]
    }

    /// 构造在首次仓库扫描之前即已注入完整隔离 Git 环境的 `AppState`（RES-R1-P1-04）
    fn new_isolated_app_state(&self, data_dir: &Path) -> AppState {
        let state = AppState::with_data_dir(data_dir);
        state.set_git_env_overrides(self.isolated_git_envs());
        self.assert_state_confined(&state);
        state
    }

    fn active_subdir(&self, name: &str) -> PathBuf {
        let dir = self.active_data_dir.join(name);
        fs::create_dir_all(&dir).expect("create isolated active app-data subdir");
        let canon = canonicalize_path_within_fixture(&dir);
        assert!(
            canon.starts_with(&self.active_data_dir)
                && canon.starts_with(&self.fixture_root)
                && !canon.starts_with(&self.decoy_data_dir),
            "isolated active subdir '{}' must stay within active_data_dir",
            canon.display()
        );
        dir
    }

    fn assert_state_confined(&self, state: &AppState) {
        let configured = state
            .repo_manager
            .configured_data_dir()
            .expect("test AppState must explicitly configure an isolated data_dir");
        let effective = state.repo_manager.data_dir();
        let configured_canon = canonicalize_path_within_fixture(&configured);
        let effective_canon = canonicalize_path_within_fixture(&effective);
        assert!(
            configured_canon.starts_with(&self.fixture_root)
                && effective_canon.starts_with(&self.fixture_root),
            "AppState data_dir escaped isolated fixture root '{}'",
            self.fixture_root.display()
        );
        assert!(
            configured_canon.starts_with(&self.active_data_dir)
                && effective_canon.starts_with(&self.active_data_dir),
            "AppState data_dir must remain under active_data_dir '{}'",
            self.active_data_dir.display()
        );
        assert!(
            !effective_canon.starts_with(&self.decoy_data_dir),
            "AppState data_dir must never touch decoy_data_dir '{}'",
            self.decoy_data_dir.display()
        );
    }

    fn assert_isolated_unchanged(&self) {
        let digest_after = digest_bookmarks_file(&self.decoy_bookmarks_path);
        assert_eq!(
            digest_after.exists, self.decoy_digest_before.exists,
            "isolated decoy bookmarks.json existence changed (before_len={}, after_len={})",
            self.decoy_digest_before.byte_len, digest_after.byte_len
        );
        assert_eq!(
            digest_after.byte_len, self.decoy_digest_before.byte_len,
            "isolated decoy bookmarks.json byte length changed (before={}, after={})",
            self.decoy_digest_before.byte_len, digest_after.byte_len
        );
        assert_eq!(
            digest_after.sha256_hex, self.decoy_digest_before.sha256_hex,
            "isolated decoy bookmarks.json SHA-256 digest changed (before={:?}, after={:?})",
            self.decoy_digest_before.sha256_hex, digest_after.sha256_hex
        );

        let active_bookmarks = self.active_data_dir.join("bookmarks.json");
        if let Ok(meta) = fs::symlink_metadata(&active_bookmarks) {
            assert!(
                !meta.file_type().is_symlink(),
                "active bookmarks.json must not be a symlink"
            );
            let canon = canonicalize_path_within_fixture(&active_bookmarks);
            assert!(
                canon.starts_with(&self.active_data_dir) && canon.starts_with(&self.fixture_root),
                "active bookmarks.json '{}' escaped isolated fixture root '{}'",
                canon.display(),
                self.fixture_root.display()
            );
        }
    }
}

/// 构造多线程 Tokio 运行时（供需要执行真实同步命令的测试使用，零 `tokio::select!` / `tokio::join!`）
fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

/// 校验同步流式帧满足契约、序列号严格递增且末尾恰有唯一 `Completed` 终态帧（匹配响应版本）
fn assert_completed_sync_frames(
    frames: &[SyncStreamFrame],
    expected_op_id: &str,
    expected_state_version: u64,
) {
    assert!(
        !frames.is_empty(),
        "sync stream for '{expected_op_id}' must emit at least one frame"
    );
    let mut prev_seq = 0u64;
    let mut terminal_count = 0usize;
    for (idx, frame) in frames.iter().enumerate() {
        validate_sync_stream_frame(frame)
            .unwrap_or_else(|err| panic!("invalid SyncStreamFrame at index {idx}: {err:?}"));
        let (op_id, seq, is_terminal) = match frame {
            SyncStreamFrame::Progress {
                operation_id, seq, ..
            }
            | SyncStreamFrame::AuthWaiting {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, false),
            SyncStreamFrame::Completed {
                operation_id, seq, ..
            }
            | SyncStreamFrame::Failed {
                operation_id, seq, ..
            }
            | SyncStreamFrame::Cancelled { operation_id, seq } => {
                (operation_id.as_str(), *seq, true)
            }
        };
        assert_eq!(op_id, expected_op_id, "sync frame operationId mismatch");
        assert!(
            seq > prev_seq,
            "SyncStreamFrame seq must strictly increase: prev={prev_seq}, cur={seq}"
        );
        prev_seq = seq;
        if is_terminal {
            terminal_count += 1;
            assert_eq!(
                idx,
                frames.len() - 1,
                "terminal frame must be the final frame in stream"
            );
        }
    }
    assert_eq!(
        terminal_count, 1,
        "sync stream must emit strictly one terminal frame"
    );
    match frames.last().expect("final frame") {
        SyncStreamFrame::Completed {
            operation_id,
            state_version,
            ..
        } => {
            assert_eq!(operation_id, expected_op_id);
            assert_eq!(
                *state_version, expected_state_version,
                "Completed terminal frame stateVersion must match SyncOperationResponse snapshot.stateVersion"
            );
        }
        other => panic!("expected Completed terminal frame for '{expected_op_id}', got {other:?}"),
    }
}

/// 构造单线程 Tokio 运行时（项目 Cargo.toml 未启用 tokio `macros` feature）
fn build_current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

/// 计算共享契约夹具 JSON 文件的绝对路径
fn contracts_fixture_path(file_name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("contracts")
        .join(file_name)
}

/// 检查 `std::process::Command` 显式设置的环境变量值是否精确匹配预期路径
fn assert_cmd_env_path(cmd: &std::process::Command, key: &str, expected: &Path) {
    let found = cmd
        .get_envs()
        .find(|(k, _)| *k == OsStr::new(key))
        .and_then(|(_, v)| v);
    assert_eq!(
        found,
        Some(expected.as_os_str()),
        "command env {key} must point to isolated fixture path {}",
        expected.display()
    );
}

/// 对应 `tests/fixtures/contracts/m11-golden.json` 全部 41 个顶层契约字段
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct M11GoldenFixture {
    version: String,
    bookmark_store: BookmarkStoreSnapshot,
    bookmark_mutations: Vec<BookmarkMutationRequest>,
    window_focus_request: WindowFocusRequest,
    window_focus_responses: Vec<WindowFocusResponse>,
    init_repo_request: InitRepoRequest,
    init_repo_response: InitRepoResponse,
    clone_request: CloneRepoRequest,
    clone_frames: Vec<CloneStreamFrame>,
    clone_response: CloneRepoResponse,
    clone_cancel_request: CloneCancelRequest,
    clone_cancel_response: CloneCancelResponse,
    repo_identity_request: RepoIdentityRequest,
    repo_identity_snapshot: RepoIdentitySnapshot,
    repo_identity_update_request: RepoIdentityUpdateRequest,
    repo_identity_update_response: RepoIdentityUpdateResponse,
    list_refs_request: ListRefsRequest,
    ref_tree_snapshot: RefTreeSnapshot,
    branch_create_request: BranchCreateRequest,
    branch_rename_request: BranchRenameRequest,
    branch_delete_request: BranchDeleteRequest,
    checkout_ref_request: CheckoutRefRequest,
    merge_branch_request: MergeBranchRequest,
    rebase_branch_request: RebaseBranchRequest,
    branch_operation_response: BranchOperationResponse,
    commit_history_request: CommitHistoryRequest,
    commit_history_page: CommitHistoryPage,
    commit_detail_request: CommitDetailRequest,
    commit_detail_response: CommitDetailResponse,
    amend_baseline_request: AmendBaselineRequest,
    amend_baseline_response: AmendBaselineResponse,
    fetch_request: FetchRequest,
    pull_request: PullRequest,
    push_request: PushRequest,
    sync_frames: Vec<SyncStreamFrame>,
    sync_operation_response: SyncOperationResponse,
    commit_diff_requests: Vec<DiffRequest>,
    commit_diff_responses: Vec<DiffResponse>,
    invalid_track_upstream_start_points: Vec<Option<String>>,
    open_in_editor_requests: Vec<OpenInEditorRequest>,
    open_in_editor_results: Vec<OpenInEditorResult>,
}

/// 对应 `tests/fixtures/contracts/ipc-commands.json` 单条命令清单项
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IpcCommandManifestEntry {
    name: String,
    implemented_in_wave: String,
    arg_keys: Vec<String>,
}

/// 对应 `tests/fixtures/contracts/ipc-commands.json` 根结构
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IpcCommandManifest {
    version: String,
    commands: Vec<IpcCommandManifestEntry>,
}

#[test]
fn wave_11p_golden_json_lossless_roundtrip_and_contract_helpers() {
    let golden_path = contracts_fixture_path("m11-golden.json");
    let raw_text = fs::read_to_string(&golden_path)
        .unwrap_or_else(|err| panic!("failed reading {}: {err}", golden_path.display()));
    let raw_value: Value =
        serde_json::from_str(&raw_text).expect("m11-golden.json must be valid JSON");

    let top_obj = raw_value
        .as_object()
        .expect("m11-golden.json root must be a JSON object");
    assert_eq!(
        top_obj.len(),
        41,
        "m11-golden.json must contain strictly 41 top-level keys"
    );

    // 1. 反序列化为 Rust 强类型 DTO，除 commitDiffRequests/Responses 外其余 39 键做原始 Value 无损往返
    let parsed: M11GoldenFixture =
        serde_json::from_value(raw_value.clone()).expect("deserialize M11GoldenFixture");
    assert_eq!(parsed.version, "v11P-1");

    let roundtrip_value =
        serde_json::to_value(&parsed).expect("re-serialize M11GoldenFixture to JSON");
    let roundtrip_obj = roundtrip_value
        .as_object()
        .expect("re-serialized M11GoldenFixture must be an object");
    assert_eq!(roundtrip_obj.len(), 41);
    for (key, orig_val) in top_obj {
        if key == "commitDiffRequests" || key == "commitDiffResponses" {
            continue;
        }
        assert_eq!(
            roundtrip_obj.get(key),
            Some(orig_val),
            "M11GoldenFixture key '{key}' serde roundtrip must be lossless"
        );
    }

    let reparsed_commit_diff_reqs: Vec<DiffRequest> = serde_json::from_value(
        serde_json::to_value(&parsed.commit_diff_requests)
            .expect("re-serialize commitDiffRequests"),
    )
    .expect("re-deserialize commitDiffRequests");
    assert_eq!(reparsed_commit_diff_reqs, parsed.commit_diff_requests);

    let reparsed_commit_diff_resps: Vec<DiffResponse> = serde_json::from_value(
        serde_json::to_value(&parsed.commit_diff_responses)
            .expect("re-serialize commitDiffResponses"),
    )
    .expect("re-deserialize commitDiffResponses");
    assert_eq!(reparsed_commit_diff_resps, parsed.commit_diff_responses);

    // 验证 `turret_lib::ipc::*` 重导出与 `turret_lib::ipc_m11::*` 为同一类型
    let _reexport_bookmark_store: &ipc::BookmarkStoreSnapshot = &parsed.bookmark_store;
    let _reexport_sync_resp: &ipc::SyncOperationResponse = &parsed.sync_operation_response;

    // 核对关键金样覆盖面（含 Parent 1 / Parent 2 / 根提交空树语义与白名单强枚举）
    assert_eq!(parsed.bookmark_mutations.len(), 7);
    assert_eq!(parsed.window_focus_responses.len(), 3);
    assert!(parsed
        .window_focus_responses
        .iter()
        .any(|r| r.outcome == WindowFocusOutcome::OpenedNew));
    assert!(parsed
        .window_focus_responses
        .iter()
        .any(|r| r.outcome == WindowFocusOutcome::FocusedExisting));
    assert!(parsed
        .window_focus_responses
        .iter()
        .any(|r| r.outcome == WindowFocusOutcome::ReservedConcurrent));
    assert!(parsed
        .commit_history_page
        .entries
        .iter()
        .any(|entry| entry.is_merge && entry.parent_oids.len() >= 2));
    assert!(parsed
        .commit_history_page
        .entries
        .iter()
        .any(|entry| entry.is_root && entry.parent_oids.is_empty()));
    assert!(!parsed.repo_identity_update_response.all_succeeded);
    assert_eq!(parsed.repo_identity_update_response.results.len(), 3);
    assert_eq!(
        parsed.repo_identity_update_response.results[0].git_config_key,
        RepoIdentityGitConfigKey::UserName
    );
    assert_eq!(
        parsed.repo_identity_update_response.results[0].requested_op,
        RepoIdentityPatchOp::Set
    );
    assert_eq!(
        parsed.repo_identity_update_response.results[1].git_config_key,
        RepoIdentityGitConfigKey::UserEmail
    );
    assert_eq!(
        parsed.repo_identity_update_response.results[1].requested_op,
        RepoIdentityPatchOp::Keep
    );
    assert_eq!(
        parsed.repo_identity_update_response.results[2].git_config_key,
        RepoIdentityGitConfigKey::CommitGpgSign
    );
    assert_eq!(
        parsed.repo_identity_update_response.results[2].requested_op,
        RepoIdentityPatchOp::Clear
    );

    assert_eq!(parsed.commit_diff_requests.len(), 3);
    assert_eq!(parsed.commit_diff_responses.len(), 3);
    assert_eq!(
        parsed.commit_diff_requests[0].commit_oid.as_deref(),
        Some("cccccccccccccccccccccccccccccccccccccccc")
    );
    assert_eq!(
        parsed.commit_diff_requests[0].parent_oid.as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    assert_eq!(
        parsed.commit_diff_requests[1].parent_oid.as_deref(),
        Some("dddddddddddddddddddddddddddddddddddddddd")
    );
    assert_eq!(
        parsed.commit_diff_requests[2].commit_oid.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(parsed.commit_diff_requests[2].parent_oid, None);
    assert_eq!(parsed.commit_diff_responses[2].parent_oid, None);
    assert!(parsed.commit_diff_responses[2]
        .lines
        .iter()
        .all(|line| line.kind == DiffLineKind::Addition));

    for req in &parsed.commit_diff_requests {
        validate_commit_diff_request(req).expect("golden commitDiffRequest must validate");
    }

    // 2. 校验白名单单仓身份配置键、枚举映射与整数边界常量
    assert_eq!(MAX_JS_SAFE_INT, 9_007_199_254_740_991);
    assert_eq!(MAX_HISTORY_PAGE_LIMIT, 1_000);
    assert_eq!(MAX_COMMIT_HISTORY_LIMIT, MAX_HISTORY_PAGE_LIMIT);
    assert_eq!(MIN_EXPECTED_STATE_VERSION, 1);

    assert_eq!(
        ALLOWED_REPO_IDENTITY_GIT_KEYS,
        ["user.name", "user.email", "commit.gpgSign"]
    );
    assert_eq!(RepoIdentityField::UserName.git_config_key(), "user.name");
    assert_eq!(RepoIdentityField::UserEmail.git_config_key(), "user.email");
    assert_eq!(
        RepoIdentityField::GpgSign.git_config_key(),
        "commit.gpgSign"
    );
    for allowed in ALLOWED_REPO_IDENTITY_GIT_KEYS {
        assert!(
            is_allowed_repo_identity_git_key(allowed),
            "allowlisted identity key '{allowed}' must pass"
        );
    }
    for forbidden in [
        "",
        "core.hooksPath",
        "credential.helper",
        "core.sshCommand",
        "user.signingkey",
        "user.signingKey",
        "gpg.program",
    ] {
        assert!(
            !is_allowed_repo_identity_git_key(forbidden),
            "non-allowlisted key '{forbidden}' must be rejected"
        );
    }

    // 3. 校验 `validate_repo_identity_update_request`
    validate_repo_identity_update_request(&parsed.repo_identity_update_request)
        .expect("golden repoIdentityUpdateRequest must validate");

    let invalid_identity_cases = [
        RepoIdentityUpdateRequest {
            repo_id: "   ".to_string(),
            operation_id: "op-id-1".to_string(),
            expected_config_version: "cfg-v1".to_string(),
            expected_common_git_dir_path: "/repo/.git".to_string(),
            user_name: StringFieldPatch::Keep,
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Keep,
        },
        RepoIdentityUpdateRequest {
            repo_id: "repo-1".to_string(),
            operation_id: String::new(),
            expected_config_version: "cfg-v1".to_string(),
            expected_common_git_dir_path: "/repo/.git".to_string(),
            user_name: StringFieldPatch::Keep,
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Keep,
        },
        RepoIdentityUpdateRequest {
            repo_id: "repo-1".to_string(),
            operation_id: "op-id-2".to_string(),
            expected_config_version: String::new(),
            expected_common_git_dir_path: "/repo/.git".to_string(),
            user_name: StringFieldPatch::Keep,
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Keep,
        },
        RepoIdentityUpdateRequest {
            repo_id: "repo-1".to_string(),
            operation_id: "op-id-3".to_string(),
            expected_config_version: "cfg-v1".to_string(),
            expected_common_git_dir_path: "  ".to_string(),
            user_name: StringFieldPatch::Keep,
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Keep,
        },
        RepoIdentityUpdateRequest {
            repo_id: "repo-1".to_string(),
            operation_id: "op-id-4".to_string(),
            expected_config_version: "cfg-v1".to_string(),
            expected_common_git_dir_path: "/repo/.git".to_string(),
            user_name: StringFieldPatch::Set {
                value: "Bad\nInjected".to_string(),
            },
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Set {
                value: GpgSignSetting::Disabled,
            },
        },
    ];
    for bad_req in &invalid_identity_cases {
        let err = validate_repo_identity_update_request(bad_req)
            .expect_err("invalid identity update request must fail");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }

    // 4. 校验 `validate_clone_request`
    validate_clone_request(&parsed.clone_request).expect("golden cloneRequest must validate");
    let bad_clone = CloneRepoRequest {
        remote_url: "   ".to_string(),
        target_path: "/tmp/target".to_string(),
        branch: None,
        auth_mode: SyncAuthMode::ForegroundInteractive,
        operation_id: "op-clone-bad".to_string(),
    };
    assert_eq!(
        validate_clone_request(&bad_clone)
            .expect_err("blank remoteUrl must fail")
            .code,
        AppErrorCode::InvalidInput
    );
    let bad_clone_target = CloneRepoRequest {
        remote_url: "https://example.com/org/repo.git".to_string(),
        target_path: String::new(),
        branch: None,
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-clone-bad-target".to_string(),
    };
    assert_eq!(
        validate_clone_request(&bad_clone_target)
            .expect_err("empty targetPath must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // 5. 校验 `validate_history_request` 与 `validate_checkout_ref_request`
    validate_history_request(&parsed.commit_history_request)
        .expect("golden commitHistoryRequest must validate");
    validate_checkout_ref_request(&parsed.checkout_ref_request)
        .expect("golden checkoutRefRequest must validate");

    // 6. 校验 `validate_fetch_request` / `validate_pull_request` / `validate_push_request` / `validate_sync_request` 与流式帧校验
    validate_fetch_request(&parsed.fetch_request).expect("golden fetchRequest must validate");
    validate_pull_request(&parsed.pull_request).expect("golden pullRequest must validate");
    validate_push_request(&parsed.push_request).expect("golden pushRequest must validate");
    validate_sync_request("repo-1", "op-sync-ok", Some("origin"), Some("main"))
        .expect("valid sync args must pass");
    for frame in &parsed.clone_frames {
        validate_clone_stream_frame(frame).expect("golden clone frame must validate");
    }
    for frame in &parsed.sync_frames {
        validate_sync_stream_frame(frame).expect("golden sync frame must validate");
    }

    assert_eq!(
        validate_sync_request("", "op-sync-1", Some("origin"), None)
            .expect_err("empty repo_id must fail")
            .code,
        AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_sync_request("repo-1", "   ", Some("origin"), None)
            .expect_err("blank operation_id must fail")
            .code,
        AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_sync_request("repo-1", "op-sync-2", Some("   "), None)
            .expect_err("blank remote_name must fail")
            .code,
        AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_sync_request("repo-1", "op-sync-3", Some("origin"), Some("  "))
            .expect_err("blank branch_name must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // 7. 校验生产 `parse_git_clone_progress_chunk`（多阶段解析、`\r` 覆盖与无百分比不伪造）
    let sample_chunk = concat!(
        "remote: Enumerating objects: 42, done.\n",
        "remote: Counting objects:  50% (21/42)\rremote: Counting objects: 100% (42/42), done.\n",
        "remote: Compressing objects:  75% (15/20)\r",
        "Receiving objects:  64% (64/100), 1.25 MiB | 512.00 KiB/s\r",
        "Resolving deltas:  80% (8/10)\r",
        "Checking out files:  90% (9/10)\r",
        "Updating files: 100% (10/10), done.\n"
    );
    let parsed_progress = parse_git_clone_progress_chunk(sample_chunk);
    assert!(
        parsed_progress
            .iter()
            .any(|p| p.phase == ClonePhase::Enumerating && p.percent.is_none()),
        "Enumerating without percent must keep percent=None: {parsed_progress:?}"
    );
    assert!(
        parsed_progress
            .iter()
            .any(|p| p.phase == ClonePhase::Counting && p.percent == Some(50)),
        "Counting 50% must be parsed: {parsed_progress:?}"
    );
    assert!(
        parsed_progress
            .iter()
            .any(|p| p.phase == ClonePhase::Counting && p.percent == Some(100)),
        "Counting 100% after CR overwrite must be parsed: {parsed_progress:?}"
    );
    assert!(
        parsed_progress
            .iter()
            .any(|p| p.phase == ClonePhase::Compressing && p.percent == Some(75)),
        "Compressing 75% must be parsed: {parsed_progress:?}"
    );
    assert!(
        parsed_progress.iter().any(|p| {
            p.phase == ClonePhase::Receiving
                && p.percent == Some(64)
                && p.received == Some(64)
                && p.total == Some(100)
        }),
        "Receiving 64% (64/100) must be parsed: {parsed_progress:?}"
    );
    assert!(
        parsed_progress
            .iter()
            .any(|p| p.phase == ClonePhase::Resolving && p.percent == Some(80)),
        "Resolving 80% must be parsed: {parsed_progress:?}"
    );
    assert!(
        parsed_progress
            .iter()
            .any(|p| p.phase == ClonePhase::CheckingOut && p.percent == Some(90)),
        "Checking out 90% must be parsed: {parsed_progress:?}"
    );
    assert!(
        parsed_progress
            .iter()
            .any(|p| p.phase == ClonePhase::CheckingOut && p.percent == Some(100)),
        "Updating files 100% must map to CheckingOut: {parsed_progress:?}"
    );
}

#[test]
fn wave_11p_ipc_command_registry_bidirectional_diff_62_commands() {
    let manifest_path = contracts_fixture_path("ipc-commands.json");
    let raw = fs::read_to_string(&manifest_path)
        .unwrap_or_else(|err| panic!("failed reading {}: {err}", manifest_path.display()));
    let manifest: IpcCommandManifest =
        serde_json::from_str(&raw).expect("ipc-commands.json must deserialize");

    assert_eq!(manifest.version, "v11P-1");
    assert_eq!(
        manifest.commands.len(),
        66,
        "ipc-commands.json must declare strictly 66 commands"
    );
    assert_eq!(
        REGISTERED_IPC_COMMANDS.len(),
        66,
        "REGISTERED_IPC_COMMANDS must register strictly 66 commands"
    );

    let mut manifest_set = BTreeSet::new();
    for entry in &manifest.commands {
        assert!(
            !entry.implemented_in_wave.trim().is_empty(),
            "implementedInWave must be non-empty for {}",
            entry.name
        );
        assert!(
            manifest_set.insert(entry.name.as_str()),
            "duplicate command '{}' in ipc-commands.json",
            entry.name
        );
    }

    let mut rust_set = BTreeSet::new();
    for &cmd in REGISTERED_IPC_COMMANDS {
        assert!(
            rust_set.insert(cmd),
            "duplicate command '{cmd}' in REGISTERED_IPC_COMMANDS"
        );
    }

    let only_in_manifest: Vec<&str> = manifest_set.difference(&rust_set).copied().collect();
    let only_in_rust: Vec<&str> = rust_set.difference(&manifest_set).copied().collect();
    assert!(
        only_in_manifest.is_empty(),
        "commands in ipc-commands.json missing from Rust registry: {only_in_manifest:?}"
    );
    assert!(
        only_in_rust.is_empty(),
        "commands in Rust registry missing from ipc-commands.json: {only_in_rust:?}"
    );

    let find_args = |name: &str| -> &[String] {
        manifest
            .commands
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("missing command '{name}' in ipc-commands.json"))
            .arg_keys
            .as_slice()
    };
    assert_eq!(find_args("repo_close"), &["repoId"]);
    assert_eq!(find_args("repo_open_in_editor"), &["request"]);
    assert_eq!(find_args("repo_apply_hunk"), &["request"]);
    assert_eq!(find_args("repo_discard_files"), &["request"]);
    assert_eq!(find_args("repo_append_gitignore"), &["request"]);
    for wave3a_cmd in [
        "repo_list_stashes",
        "repo_get_stash_detail",
        "repo_stash_save",
        "repo_stash_apply",
        "repo_stash_pop",
        "repo_stash_drop",
        "repo_revert_commit",
        "repo_revert_continue",
        "repo_revert_abort",
        "repo_reset_commit",
    ] {
        assert_eq!(find_args(wave3a_cmd), &["request"]);
    }
    assert!(find_args("bookmarks_list").is_empty());
    for stream_cmd in [
        "repo_clone",
        "repo_fetch",
        "repo_pull",
        "repo_push",
        "repo_force_push_with_lease",
    ] {
        assert_eq!(
            find_args(stream_cmd),
            &["request", "onEvent"],
            "streaming command '{stream_cmd}' must use [request, onEvent]"
        );
    }
}

#[test]
fn wave_11p_stub_commands_and_repo_close_contract() {
    let app_data_fixture = IsolatedAppDataFixture::new("stub-cmds");
    let isolated_data_dir = app_data_fixture.active_data_dir().to_path_buf();

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let state = app_data_fixture.new_isolated_app_state(&isolated_data_dir);

        // 1. `repo_close`：空 ID 返回 InvalidInput，未打开仓库 ID 幂等返回 Ok(false)
        let empty_err = commands::repo_close_in_state(&state, String::new())
            .await
            .expect_err("empty repoId must fail with InvalidInput");
        assert_eq!(empty_err.code, AppErrorCode::InvalidInput);

        let blank_err = commands::repo_close_in_state(&state, "   ".to_string())
            .await
            .expect_err("blank repoId must fail with InvalidInput");
        assert_eq!(blank_err.code, AppErrorCode::InvalidInput);

        let closed_missing =
            commands::repo_close_in_state(&state, "wave-11p-nonexistent-repo-id".to_string())
                .await
                .expect("closing an unopened repoId must succeed with false");
        assert!(!closed_missing);

        // 2. 已接入波次 11A 的 10 个命令：全部在隔离 AppState 上校验真实行为、必填成功字段与精确错误类别（P0-06 / P2-03 / P2-07）
        let bookmarks_snapshot = commands::bookmarks_list_in_state(&state)
            .await
            .expect("11A bookmarks_list_in_state must succeed");
        assert!(bookmarks_snapshot.schema_version >= 1);

        let folder_name = format!("wave-11p-folder-{}", std::process::id());
        let after_create_folder = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::CreateFolder {
                name: folder_name.clone(),
                parent_id: None,
            },
        )
        .await
        .expect("11A bookmarks_mutate_in_state CreateFolder must succeed");
        let created_folder_id = after_create_folder
            .folders
            .iter()
            .find(|folder| folder.name == folder_name)
            .map(|folder| folder.id.clone())
            .expect("created folder must exist in bookmark snapshot");
        let after_remove_folder = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::RemoveFolder {
                folder_id: created_folder_id.clone(),
            },
        )
        .await
        .expect("11A bookmarks_mutate_in_state RemoveFolder must succeed");
        assert!(!after_remove_folder
            .folders
            .iter()
            .any(|folder| folder.id == created_folder_id));

        let err_bad_bookmark = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::AddBookmark {
                name: "   ".to_string(),
                worktree_path: "   ".to_string(),
                folder_id: None,
            },
        )
        .await
        .expect_err("blank AddBookmark must fail with InvalidInput");
        assert_eq!(err_bad_bookmark.code, AppErrorCode::InvalidInput);

        let focus_fixture = DualCloneFixture::new("11p-focus-cmd");
        let missing_focus_err = commands::window_focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: focus_fixture
                    .work_root()
                    .join("definitely-missing-repo-11p")
                    .to_string_lossy()
                    .into_owned(),
                preferred_window_label: None,
                request_id: "req-focus-missing-11p".to_string(),
            },
            None,
        )
        .await
        .expect_err("nonexistent repo path must fail with InvalidInput");
        assert_eq!(missing_focus_err.code, AppErrorCode::InvalidInput);

        let opened_focus = commands::window_focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: focus_fixture.clone_a_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-11p-focus".to_string()),
                request_id: "req-focus-open-11p".to_string(),
            },
            None,
        )
        .await
        .expect("11A window_focus_or_open_repo_in_state on valid repo must succeed");
        assert_eq!(opened_focus.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(opened_focus.window_label, "win-11p-focus");
        assert!(opened_focus.snapshot.is_some());

        let refocused = commands::window_focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: focus_fixture
                    .clone_a_path()
                    .join(".git")
                    .to_string_lossy()
                    .into_owned(),
                preferred_window_label: None,
                request_id: "req-focus-again-11p".to_string(),
            },
            None,
        )
        .await
        .expect("11A window_focus_or_open_repo_in_state alias must focus existing");
        assert_eq!(refocused.outcome, WindowFocusOutcome::FocusedExisting);
        assert_eq!(refocused.window_label, opened_focus.window_label);
        assert_eq!(refocused.repo_id, opened_focus.repo_id);

        // 11A.2 四个读命令：在已打开仓返回真实结果，在未注册仓返回 InvalidInput（非 NotImplemented）
        let refs_snap = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: opened_focus.repo_id.clone(),
            },
        )
        .await
        .expect("11A repo_list_refs_in_state on open repo must succeed");
        assert_eq!(refs_snap.repo_id, opened_focus.repo_id);
        assert!(!refs_snap.local_branches.is_empty());

        let err_list_refs = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: "repo-11p-unregistered".to_string(),
            },
        )
        .await
        .expect_err("repo_list_refs_in_state on unregistered repo must fail with InvalidInput");
        assert_eq!(err_list_refs.code, AppErrorCode::InvalidInput);

        let history_page = commands::repo_list_history_in_state(
            &state,
            CommitHistoryRequest {
                repo_id: opened_focus.repo_id.clone(),
                ref_name: Some("refs/heads/main".to_string()),
                cursor: None,
                limit: 10,
                request_id: "req-history-open-11p".to_string(),
            },
        )
        .await
        .expect("11A repo_list_history_in_state on open repo must succeed");
        assert!(!history_page.entries.is_empty());
        let head_oid = history_page.entries[0].oid.clone();

        let err_list_history = commands::repo_list_history_in_state(
            &state,
            CommitHistoryRequest {
                repo_id: "repo-11p-unregistered".to_string(),
                ref_name: Some("refs/heads/main".to_string()),
                cursor: None,
                limit: 50,
                request_id: "req-history-11p".to_string(),
            },
        )
        .await
        .expect_err("repo_list_history_in_state on unregistered repo must fail with InvalidInput");
        assert_eq!(err_list_history.code, AppErrorCode::InvalidInput);

        let detail = commands::repo_get_commit_detail_in_state(
            &state,
            CommitDetailRequest {
                repo_id: opened_focus.repo_id.clone(),
                commit_oid: head_oid.clone(),
                parent_oid: None,
                request_id: "req-detail-open-11p".to_string(),
            },
        )
        .await
        .expect("11A repo_get_commit_detail_in_state on open repo must succeed");
        assert_eq!(detail.commit_oid, head_oid);
        assert!(!detail.files.is_empty());

        let err_commit_detail = commands::repo_get_commit_detail_in_state(
            &state,
            CommitDetailRequest {
                repo_id: "repo-11p-unregistered".to_string(),
                commit_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                parent_oid: None,
                request_id: "req-detail-11p".to_string(),
            },
        )
        .await
        .expect_err(
            "repo_get_commit_detail_in_state on unregistered repo must fail with InvalidInput",
        );
        assert_eq!(err_commit_detail.code, AppErrorCode::InvalidInput);

        let amend_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: opened_focus.repo_id.clone(),
            },
        )
        .await
        .expect("11A repo_get_amend_baseline_in_state on open repo must succeed");
        assert_eq!(amend_base.head_oid, head_oid);

        let err_amend_baseline = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: "repo-11p-unregistered".to_string(),
            },
        )
        .await
        .expect_err(
            "repo_get_amend_baseline_in_state on unregistered repo must fail with InvalidInput",
        );
        assert_eq!(err_amend_baseline.code, AppErrorCode::InvalidInput);

        assert!(
            commands::repo_close_in_state(&state, opened_focus.repo_id.clone())
                .await
                .expect("close opened focus fixture repo")
        );
        assert!(state
            .repo_manager
            .get_handle(&opened_focus.repo_id)
            .is_err());

        // 11A.3 三个命令：repo_init / repo_clone / repo_clone_cancel 真实执行、必填成功字段与严格清理校验
        let init_tmp = ExclusiveTempDir::new_or_panic("turret-11p-init-clone");
        let init_target = init_tmp.path().join("init-repo");
        let init_res = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: init_target.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-init-11p".to_string(),
            },
        )
        .await
        .expect("11A repo_init_in_state must succeed");
        assert_eq!(init_res.default_branch, "main");
        assert!(init_target.join(".git").exists());
        assert!(state.repo_manager.get_handle(&init_res.repo_id).is_ok());
        assert!(
            commands::repo_close_in_state(&state, init_res.repo_id.clone())
                .await
                .expect("close initialized repo")
        );
        assert!(state.repo_manager.get_handle(&init_res.repo_id).is_err());

        let err_init_blank = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: "   ".to_string(),
                default_branch: None,
                operation_id: "op-init-blank-11p".to_string(),
            },
        )
        .await
        .expect_err("blank repo_init target_path must fail with InvalidInput");
        assert_eq!(err_init_blank.code, AppErrorCode::InvalidInput);

        let clone_target = init_tmp.path().join("cloned-repo");
        let clone_res = commands::repo_clone_in_state(
            &state,
            CloneRepoRequest {
                remote_url: focus_fixture.remote().file_url(),
                target_path: clone_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-clone-11p".to_string(),
            },
            tauri::ipc::Channel::new(|_| Ok(())),
        )
        .await
        .expect("11A repo_clone_in_state from local bare remote must succeed");
        assert_eq!(clone_res.operation_id, "op-clone-11p");
        assert_eq!(clone_res.terminal_kind, CloneTerminalKind::Completed);
        assert_eq!(clone_res.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(clone_res.retained_temp_path.is_none());
        let cloned_repo_id = clone_res
            .repo_id
            .clone()
            .expect("completed repo_clone must return non-empty repo_id");
        assert!(clone_res.worktree_path.is_some());
        assert!(clone_target.join(".git").is_dir());
        assert!(state.repo_manager.get_handle(&cloned_repo_id).is_ok());
        assert!(
            commands::repo_close_in_state(&state, cloned_repo_id.clone())
                .await
                .expect("close cloned repo")
        );
        assert!(state.repo_manager.get_handle(&cloned_repo_id).is_err());

        let err_cancel_blank = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: "   ".to_string(),
        })
        .await
        .expect_err("blank repo_clone_cancel operation_id must fail with InvalidInput");
        assert_eq!(err_cancel_blank.code, AppErrorCode::InvalidInput);

        let unknown_cancel = commands::repo_clone_cancel(CloneCancelRequest {
            operation_id: "op-clone-11p-unknown".to_string(),
        })
        .await
        .expect(
            "unknown operation_id repo_clone_cancel must return structured idempotent response",
        );
        assert_eq!(unknown_cancel.operation_id, "op-clone-11p-unknown");
        assert!(!unknown_cancel.accepted);
        assert!(unknown_cancel.already_terminal);
        assert_eq!(unknown_cancel.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(unknown_cancel.retained_temp_path.is_none());

        // 3a. 已在 11B.4 实现的 repo_fetch / repo_pull / repo_push 对未注册 repo_id 返回 InvalidInput（不再是 NotImplemented 桩）

        let err_repo_fetch = commands::repo_fetch(
            FetchRequest {
                repo_id: "repo-11p".to_string(),
                remote_name: Some("origin".to_string()),
                prune: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-fetch-11p".to_string(),
                expected_state_version: 1,
            },
            tauri::ipc::Channel::new(|_| Ok(())),
        )
        .await
        .expect_err("repo_fetch with unregistered repo_id must return InvalidInput");
        assert_eq!(err_repo_fetch.code, AppErrorCode::InvalidInput);

        let err_repo_pull = commands::repo_pull(
            PullRequest {
                repo_id: "repo-11p".to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Rebase,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-pull-11p".to_string(),
                expected_state_version: 1,
            },
            tauri::ipc::Channel::new(|_| Ok(())),
        )
        .await
        .expect_err("repo_pull with unregistered repo_id must return InvalidInput");
        assert_eq!(err_repo_pull.code, AppErrorCode::InvalidInput);

        let err_repo_push = commands::repo_push(
            PushRequest {
                repo_id: "repo-11p".to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-push-11p".to_string(),
                expected_state_version: 1,
            },
            tauri::ipc::Channel::new(|_| Ok(())),
        )
        .await
        .expect_err("repo_push with unregistered repo_id must return InvalidInput");
        assert_eq!(err_repo_push.code, AppErrorCode::InvalidInput);

        // 3b. 11C.1 已实现的 6 个分支写命令与 11D.3 已实现的 2 个单仓身份命令在未注册 repoId 下均返回 `AppErrorCode::InvalidInput`

        let err_branch_create = commands::repo_branch_create(BranchCreateRequest {
            repo_id: "repo-11p".to_string(),
            name: "feat/11p".to_string(),
            start_point: None,
            checkout_after_create: true,
            track_upstream: false,
            operation_id: "op-br-create-11p".to_string(),
            expected_state_version: 1,
        })
        .await
        .expect_err("repo_branch_create with unregistered repo_id must return InvalidInput");
        assert_eq!(err_branch_create.code, AppErrorCode::InvalidInput);

        let err_branch_rename = commands::repo_branch_rename(BranchRenameRequest {
            repo_id: "repo-11p".to_string(),
            old_name: "feat/11p".to_string(),
            new_name: "feat/11p-v2".to_string(),
            operation_id: "op-br-rename-11p".to_string(),
            expected_state_version: 1,
        })
        .await
        .expect_err("repo_branch_rename with unregistered repo_id must return InvalidInput");
        assert_eq!(err_branch_rename.code, AppErrorCode::InvalidInput);

        let err_branch_delete = commands::repo_branch_delete(BranchDeleteRequest {
            repo_id: "repo-11p".to_string(),
            name: "feat/11p-v2".to_string(),
            force: false,
            expected_oid: None,
            operation_id: "op-br-delete-11p".to_string(),
            expected_state_version: 1,
        })
        .await
        .expect_err("repo_branch_delete with unregistered repo_id must return InvalidInput");
        assert_eq!(err_branch_delete.code, AppErrorCode::InvalidInput);

        let err_checkout_ref = commands::repo_checkout_ref(CheckoutRefRequest {
            repo_id: "repo-11p".to_string(),
            target_ref: "refs/heads/main".to_string(),
            intent: RefSelectionIntent::Checkout,
            operation_id: "op-checkout-11p".to_string(),
            expected_state_version: 1,
            expected_target_oid: None,
        })
        .await
        .expect_err("repo_checkout_ref with unregistered repo_id must return InvalidInput");
        assert_eq!(err_checkout_ref.code, AppErrorCode::InvalidInput);

        let err_merge_branch = commands::repo_merge_branch(MergeBranchRequest {
            repo_id: "repo-11p".to_string(),
            source_ref: "refs/heads/feat/11p".to_string(),
            no_fast_forward: true,
            operation_id: "op-merge-11p".to_string(),
            expected_state_version: 1,
        })
        .await
        .expect_err("repo_merge_branch with unregistered repo_id must return InvalidInput");
        assert_eq!(err_merge_branch.code, AppErrorCode::InvalidInput);

        let err_rebase_branch = commands::repo_rebase_branch(RebaseBranchRequest {
            repo_id: "repo-11p".to_string(),
            onto_ref: "refs/remotes/origin/main".to_string(),
            operation_id: "op-rebase-11p".to_string(),
            expected_state_version: 1,
        })
        .await
        .expect_err("repo_rebase_branch with unregistered repo_id must return InvalidInput");
        assert_eq!(err_rebase_branch.code, AppErrorCode::InvalidInput);

        let err_get_identity = commands::repo_get_identity(RepoIdentityRequest {
            repo_id: "repo-11p".to_string(),
        })
        .await
        .expect_err("repo_get_identity with unregistered repo_id must return InvalidInput");
        assert_eq!(err_get_identity.code, AppErrorCode::InvalidInput);

        let err_set_identity = commands::repo_set_identity(RepoIdentityUpdateRequest {
            repo_id: "repo-11p".to_string(),
            operation_id: "op-set-id-11p".to_string(),
            expected_config_version: "cfg-v1".to_string(),
            expected_common_git_dir_path: "/tmp/repo/.git".to_string(),
            user_name: StringFieldPatch::Keep,
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Keep,
        })
        .await
        .expect_err("repo_set_identity with unregistered repo_id must return InvalidInput");
        assert_eq!(err_set_identity.code, AppErrorCode::InvalidInput);
    });

    app_data_fixture.assert_isolated_unchanged();
}

#[test]
fn wave_11p_r2_contract_hardening_and_smoke_regressions() {
    let app_data_fixture = IsolatedAppDataFixture::new("r2-hardening");
    let golden_raw = fs::read_to_string(contracts_fixture_path("m11-golden.json"))
        .expect("read m11-golden.json");
    let golden: Value = serde_json::from_str(&golden_raw).expect("parse m11-golden.json");

    // 1. P1-05：RepoIdentityUpdateRequest 及补丁严格拒收未知字段（含 userSigningKey）与非法枚举值
    let mut bad_identity_req = golden["repoIdentityUpdateRequest"].clone();
    bad_identity_req["userSigningKey"] = json!("KEYID-0xDEADBEEF");
    assert!(
        serde_json::from_value::<RepoIdentityUpdateRequest>(bad_identity_req.clone()).is_err(),
        "RepoIdentityUpdateRequest must reject unknown field userSigningKey"
    );
    assert!(
        serde_json::from_value::<StringFieldPatch>(json!({ "op": "keep", "value": "leak" }))
            .is_err(),
        "StringFieldPatch::Keep must reject extra value field"
    );
    assert!(
        serde_json::from_value::<StringFieldPatch>(json!({ "op": "clear", "extra": 1 })).is_err(),
        "StringFieldPatch::Clear must reject extra unknown field"
    );
    assert!(
        serde_json::from_value::<GpgSignFieldPatch>(
            json!({ "op": "set", "value": "Enabled", "userSigningKey": "ABC" })
        )
        .is_err(),
        "GpgSignFieldPatch::Set must reject extra unknown field"
    );
    assert!(
        serde_json::from_value::<RepoIdentityFieldWriteResult>(json!({
            "field": "gpgSign",
            "gitConfigKey": "user.signingKey",
            "requestedOp": "set",
            "succeeded": true,
            "error": null
        }))
        .is_err(),
        "RepoIdentityFieldWriteResult must reject non-allowlisted gitConfigKey"
    );
    assert!(
        serde_json::from_value::<RepoIdentityFieldWriteResult>(json!({
            "field": "userName",
            "gitConfigKey": "user.name",
            "requestedOp": "unset",
            "succeeded": true,
            "error": null
        }))
        .is_err(),
        "RepoIdentityFieldWriteResult must reject non-allowlisted requestedOp"
    );

    // 2. P1-06：DiffRequest / DiffResponse Parent 1/Parent 2 切换、根提交空树与 validate_commit_diff_request
    let commit_diff_p1 = DiffRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "src/lib/ipc.ts".to_string(),
        basis: DiffBasis::Commit,
        ignore_whitespace: false,
        state_version: 11,
        index_version: 4,
        request_id: Some("req-diff-p1".to_string()),
        hunk_index: Some(0),
        chunk_index: Some(0),
        commit_oid: Some("cccccccccccccccccccccccccccccccccccccccc".to_string()),
        parent_oid: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
    };
    validate_commit_diff_request(&commit_diff_p1).expect("Commit diff vs Parent 1 must validate");

    let mut commit_diff_p2 = commit_diff_p1.clone();
    commit_diff_p2.request_id = Some("req-diff-p2".to_string());
    commit_diff_p2.parent_oid = Some("dddddddddddddddddddddddddddddddddddddddd".to_string());
    validate_commit_diff_request(&commit_diff_p2).expect("Commit diff vs Parent 2 must validate");

    let mut commit_diff_root = commit_diff_p1.clone();
    commit_diff_root.request_id = Some("req-diff-root".to_string());
    commit_diff_root.commit_oid = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string());
    commit_diff_root.parent_oid = None;
    validate_commit_diff_request(&commit_diff_root)
        .expect("Root commit diff with parent_oid=None (empty tree) must validate");

    let invalid_commit_diffs = [
        {
            let mut r = commit_diff_p1.clone();
            r.commit_oid = None;
            r
        },
        {
            let mut r = commit_diff_p1.clone();
            r.commit_oid = Some("   ".to_string());
            r
        },
        {
            let mut r = commit_diff_p1.clone();
            r.commit_oid = Some("--upload-pack".to_string());
            r
        },
        {
            let mut r = commit_diff_p1.clone();
            r.parent_oid = Some("   ".to_string());
            r
        },
        {
            let mut r = commit_diff_p1.clone();
            r.parent_oid = Some("-p".to_string());
            r
        },
        {
            let mut r = commit_diff_p1.clone();
            r.state_version = MAX_JS_SAFE_INT + 1;
            r
        },
        {
            let mut r = commit_diff_p1.clone();
            r.index_version = MAX_JS_SAFE_INT + 1;
            r
        },
    ];
    for bad_diff in &invalid_commit_diffs {
        assert_eq!(
            validate_commit_diff_request(bad_diff)
                .expect_err("invalid commit DiffRequest must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    // 3. P1-09：整数边界负例（MAX_JS_SAFE_INT + 1、limit = 0 / 1001、expected_state_version = 0、percent = 101、total = 0、received > total）
    for bad_limit in [0_u32, MAX_HISTORY_PAGE_LIMIT + 1] {
        let req = CommitHistoryRequest {
            repo_id: "repo-1".to_string(),
            ref_name: Some("refs/heads/main".to_string()),
            cursor: None,
            limit: bad_limit,
            request_id: "hist-limit-boundary".to_string(),
        };
        assert_eq!(
            validate_history_request(&req)
                .expect_err("out-of-range history limit must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    }
    let bad_cursor_offset = CommitHistoryRequest {
        repo_id: "repo-1".to_string(),
        ref_name: Some("refs/heads/main".to_string()),
        cursor: Some(CommitHistoryCursor {
            last_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            last_committer_timestamp_sec: 1_730_000_100,
            offset: MAX_JS_SAFE_INT + 1,
        }),
        limit: 10,
        request_id: "hist-offset-overflow".to_string(),
    };
    assert_eq!(
        validate_history_request(&bad_cursor_offset)
            .expect_err("cursor.offset > MAX_JS_SAFE_INT must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    for bad_version in [0_u64, MAX_JS_SAFE_INT + 1] {
        assert_eq!(
            validate_fetch_request(&FetchRequest {
                repo_id: "repo-1".to_string(),
                remote_name: Some("origin".to_string()),
                prune: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-fetch-bad-ver".to_string(),
                expected_state_version: bad_version,
            })
            .expect_err("invalid fetch expected_state_version must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_pull_request(&PullRequest {
                repo_id: "repo-1".to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-pull-bad-ver".to_string(),
                expected_state_version: bad_version,
            })
            .expect_err("invalid pull expected_state_version must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_push_request(&PushRequest {
                repo_id: "repo-1".to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-push-bad-ver".to_string(),
                expected_state_version: bad_version,
            })
            .expect_err("invalid push expected_state_version must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_checkout_ref_request(&CheckoutRefRequest {
                repo_id: "repo-1".to_string(),
                target_ref: "refs/heads/main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-co-bad-ver".to_string(),
                expected_state_version: bad_version,
                expected_target_oid: None,
            })
            .expect_err("invalid checkout expected_state_version must fail")
            .code,
            AppErrorCode::InvalidInput
        );
    }

    let invalid_clone_frames = [
        // percent = 101
        CloneStreamFrame::Progress {
            operation_id: "op-c1".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(101),
            received: Some(50),
            total: Some(100),
            message: None,
        },
        // total = 0 且 percent = 100
        CloneStreamFrame::Progress {
            operation_id: "op-c2".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(100),
            received: Some(0),
            total: Some(0),
            message: None,
        },
        // total = 0 且 percent = None
        CloneStreamFrame::Progress {
            operation_id: "op-c3".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: None,
            received: Some(0),
            total: Some(0),
            message: None,
        },
        // received > total
        CloneStreamFrame::Progress {
            operation_id: "op-c4".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(100),
            received: Some(101),
            total: Some(100),
            message: None,
        },
        // total = None 但伪造 percent
        CloneStreamFrame::Progress {
            operation_id: "op-c5".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(42),
            received: Some(42),
            total: None,
            message: None,
        },
        // seq = MAX_JS_SAFE_INT + 1
        CloneStreamFrame::Cancelled {
            operation_id: "op-c6".to_string(),
            seq: MAX_JS_SAFE_INT + 1,
            cleanup_status: CloneCleanupStatus::Cleaned,
            retained_temp_path: None,
        },
        // state_version = MAX_JS_SAFE_INT + 1
        CloneStreamFrame::Completed {
            operation_id: "op-c7".to_string(),
            seq: 2,
            repo_id: "repo-1".to_string(),
            worktree_path: "/tmp/repo".to_string(),
            canonical_git_dir_path: "/tmp/repo/.git".to_string(),
            state_version: MAX_JS_SAFE_INT + 1,
        },
    ];
    for frame in &invalid_clone_frames {
        assert_eq!(
            validate_clone_stream_frame(frame)
                .expect_err("invalid CloneStreamFrame must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    let invalid_sync_frames = [
        SyncStreamFrame::Progress {
            operation_id: "op-s1".to_string(),
            seq: 1,
            phase: "Fetching".to_string(),
            percent: Some(101),
            message: None,
        },
        SyncStreamFrame::Completed {
            operation_id: "op-s2".to_string(),
            seq: MAX_JS_SAFE_INT + 1,
            state_version: 1,
        },
        SyncStreamFrame::Completed {
            operation_id: "op-s3".to_string(),
            seq: 1,
            state_version: 0,
        },
        SyncStreamFrame::Failed {
            operation_id: "op-s4".to_string(),
            seq: 0,
            error: AppError::auth_failed("auth failed", None),
        },
    ];
    for frame in &invalid_sync_frames {
        assert_eq!(
            validate_sync_stream_frame(frame)
                .expect_err("invalid SyncStreamFrame must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    // 4. P1-08（publish: true + NonInteractive 被拒）与 P2-10（BrowseHistory 拒入 checkout）
    let bad_publish_push = PushRequest {
        repo_id: "repo-1".to_string(),
        remote_name: Some("origin".to_string()),
        branch_name: Some("feat/m11".to_string()),
        set_upstream: true,
        publish: true,
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-publish-noninteractive".to_string(),
        expected_state_version: 1,
    };
    assert_eq!(
        validate_push_request(&bad_publish_push)
            .expect_err("publish=true + NonInteractive must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let bad_browse_checkout = CheckoutRefRequest {
        repo_id: "repo-1".to_string(),
        target_ref: "refs/heads/feat/m11".to_string(),
        intent: RefSelectionIntent::BrowseHistory,
        operation_id: "op-browse-checkout".to_string(),
        expected_state_version: 1,
        expected_target_oid: None,
    };
    assert_eq!(
        validate_checkout_ref_request(&bad_browse_checkout)
            .expect_err("BrowseHistory must be rejected by validate_checkout_ref_request")
            .code,
        AppErrorCode::InvalidInput
    );

    // 5. 异步命令与 `dispatch_ipc_smoke` 端到端校验回归
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let smoke_neg_data_dir = app_data_fixture.active_subdir("smoke-neg");

        // 5a. `commands::repo_checkout_ref` 与 `dispatch_ipc_smoke("repo_checkout_ref")` 拒收 BrowseHistory
        assert_eq!(
            commands::repo_checkout_ref(bad_browse_checkout.clone())
                .await
                .expect_err("repo_checkout_ref must reject BrowseHistory")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_checkout_ref",
                json!({ "request": bad_browse_checkout }),
                Some(smoke_neg_data_dir.clone()),
            )
            .await
            .expect_err("dispatch_ipc_smoke repo_checkout_ref must reject BrowseHistory")
            .code,
            AppErrorCode::InvalidInput
        );

        // 5b. `commands::repo_push` 与 `dispatch_ipc_smoke("repo_push")` 拒收 publish: true + NonInteractive
        assert_eq!(
            commands::repo_push(
                bad_publish_push.clone(),
                tauri::ipc::Channel::new(|_| Ok(()))
            )
            .await
            .expect_err("repo_push must reject publish=true + NonInteractive")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_push",
                json!({ "request": bad_publish_push, "onEvent": "ch-valid-1" }),
                Some(smoke_neg_data_dir.clone()),
            )
            .await
            .expect_err("dispatch_ipc_smoke repo_push must reject publish=true + NonInteractive")
            .code,
            AppErrorCode::InvalidInput
        );

        // 5c. P1-02 & R1-P2-07：`dispatch_ipc_smoke` 对流式命令的 `onEvent` 合法性严格区分正反例
        let stream_cases = [
            ("repo_clone", golden["cloneRequest"].clone()),
            ("repo_fetch", golden["fetchRequest"].clone()),
            ("repo_pull", golden["pullRequest"].clone()),
            ("repo_push", golden["pushRequest"].clone()),
        ];
        let bad_on_events = [
            None,
            Some(Value::Null),
            Some(json!("")),
            Some(json!("   ")),
            Some(json!({})),
            Some(json!(123)),
            Some(json!([])),
            Some(json!({ "id": null })),
            Some(json!({ "channelId": "   " })),
        ];
        for (cmd_name, req_val) in &stream_cases {
            for bad_ev in &bad_on_events {
                let payload = match bad_ev {
                    None => json!({ "request": req_val }),
                    Some(val) => json!({ "request": req_val, "onEvent": val }),
                };
                let err = dispatch_ipc_smoke(cmd_name, payload, Some(smoke_neg_data_dir.clone()))
                    .await
                    .expect_err("invalid onEvent must fail");
                assert_eq!(
                    err.code,
                    AppErrorCode::InvalidInput,
                    "{cmd_name} with invalid onEvent={bad_ev:?} must return InvalidInput"
                );
                assert!(
                    err.message.contains("onEvent"),
                    "{cmd_name} invalid onEvent={bad_ev:?} must attribute error to onEvent channel validation, got: {}",
                    err.message
                );
            }

            // 未注册 repoId + 合法 onEvent 必须穿过通道校验，报错归因不再指向 onEvent
            if *cmd_name != "repo_clone" {
                for valid_on_event in [
                    json!("ch-smoke-valid"),
                    json!({ "channelId": "ch-smoke-obj" }),
                ] {
                    let unregistered_err = dispatch_ipc_smoke(
                        cmd_name,
                        json!({ "request": req_val, "onEvent": valid_on_event }),
                        Some(smoke_neg_data_dir.clone()),
                    )
                    .await
                    .expect_err("valid onEvent with unregistered repoId must fail on repo lookup");
                    assert_eq!(unregistered_err.code, AppErrorCode::InvalidInput);
                    assert!(
                        !unregistered_err.message.contains("onEvent"),
                        "{cmd_name} with valid onEvent must pass channel check and fail on unregistered repo, got: {}",
                        unregistered_err.message
                    );
                }
            }
        }

        // 5c-1. R1-P2-07 正反例端到端区分：在已注册的隔离临时仓库上验证：
        // - 缺失/非法 onEvent 返回 InvalidInput 且错误归因明确指向 onEvent 通道校验；
        // - 合法字符串/对象 onEvent 成功通过通道校验并进入真实 repo_fetch / repo_pull / repo_push 返回有效结果；
        // - 真实事件接收回调收到有序 SyncStreamFrame 且以唯一 Completed 终态帧结束。
        let sync_smoke_dual = DualCloneFixture::new("11p-smoke-sync-channel");
        let smoke_sync_data_dir = app_data_fixture.active_subdir("smoke-sync-channel");
        let sync_open_val = dispatch_ipc_smoke(
            "repo_open",
            json!({ "path": sync_smoke_dual.clone_a_path().to_string_lossy() }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("open isolated repo for R1-P2-07 sync channel test");
        let sync_repo_id = sync_open_val["repoId"]
            .as_str()
            .expect("opened sync smoke repoId")
            .to_string();
        let mut sync_state_ver = sync_open_val["stateVersion"]
            .as_u64()
            .expect("opened sync smoke stateVersion");

        // 反例：即使目标仓库已合法注册、请求体完全有效，缺失或非法 onEvent 仍必须因 onEvent 通道校验返回 InvalidInput
        let registered_sync_cases = [
            (
                "repo_fetch",
                json!({
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "prune": false,
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-registered-bad-fetch-ch",
                    "expectedStateVersion": sync_state_ver
                }),
            ),
            (
                "repo_pull",
                json!({
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "branchName": "main",
                    "strategy": "merge",
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-registered-bad-pull-ch",
                    "expectedStateVersion": sync_state_ver
                }),
            ),
            (
                "repo_push",
                json!({
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "branchName": "main",
                    "setUpstream": false,
                    "publish": false,
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-registered-bad-push-ch",
                    "expectedStateVersion": sync_state_ver
                }),
            ),
        ];
        for (cmd_name, valid_req) in &registered_sync_cases {
            for bad_ev in &bad_on_events {
                let payload = match bad_ev {
                    None => json!({ "request": valid_req }),
                    Some(val) => json!({ "request": valid_req, "onEvent": val }),
                };
                let err = dispatch_ipc_smoke(cmd_name, payload, Some(smoke_sync_data_dir.clone()))
                    .await
                    .expect_err("invalid onEvent on registered repo must fail");
                assert_eq!(
                    err.code,
                    AppErrorCode::InvalidInput,
                    "{cmd_name} on registered repo with invalid onEvent={bad_ev:?} must return InvalidInput"
                );
                assert!(
                    err.message.contains("onEvent"),
                    "{cmd_name} on registered repo with invalid onEvent={bad_ev:?} must point to onEvent check, got: {}",
                    err.message
                );
            }
        }

        // 正例 1：repo_fetch 携带合法字符串与合法对象 onEvent 真实进入同步命令并拉取远端新提交
        let sync_remote_oid_1 = sync_smoke_dual.commit_in_b(
            "smoke_sync_fetch_1.txt",
            b"remote payload 1\n",
            "feat(b): sync channel smoke commit 1",
        );
        sync_smoke_dual
            .push_b()
            .expect("push sync_remote_oid_1 to bare remote");

        let fetch_str_val = dispatch_ipc_smoke(
            "repo_fetch",
            json!({
                "request": {
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "prune": false,
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-smoke-fetch-str",
                    "expectedStateVersion": sync_state_ver
                },
                "onEvent": "ch-smoke-valid"
            }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("repo_fetch with valid string onEvent on registered repo must succeed");
        assert_eq!(
            fetch_str_val["operationId"],
            json!("op-11p-smoke-fetch-str")
        );
        assert_eq!(fetch_str_val["snapshot"]["repoId"], json!(sync_repo_id));
        assert_eq!(fetch_str_val["refs"]["repoId"], json!(sync_repo_id));
        assert_eq!(fetch_str_val["hasConflicts"], json!(false));
        assert_eq!(fetch_str_val["rejectedNonFastForward"], json!(false));
        assert!(
            fetch_str_val["refs"]["remoteBranches"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|r| {
                    r["shortName"] == json!("origin/main")
                        && r["targetOid"] == json!(sync_remote_oid_1)
                })),
            "repo_fetch via dispatch_ipc_smoke must update origin/main to remote commit"
        );
        sync_state_ver = fetch_str_val["snapshot"]["stateVersion"]
            .as_u64()
            .expect("stateVersion after fetch str");

        let fetch_obj_val = dispatch_ipc_smoke(
            "repo_fetch",
            json!({
                "request": {
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "prune": false,
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-smoke-fetch-obj",
                    "expectedStateVersion": sync_state_ver
                },
                "onEvent": { "channelId": "ch-smoke-obj" }
            }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("repo_fetch with valid object onEvent on registered repo must succeed");
        assert_eq!(
            fetch_obj_val["operationId"],
            json!("op-11p-smoke-fetch-obj")
        );
        sync_state_ver = fetch_obj_val["snapshot"]["stateVersion"]
            .as_u64()
            .expect("stateVersion after fetch obj");

        // 正例 2：repo_pull 携带合法字符串与合法对象 onEvent 真实合入远端提交
        let pull_str_val = dispatch_ipc_smoke(
            "repo_pull",
            json!({
                "request": {
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "branchName": "main",
                    "strategy": "merge",
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-smoke-pull-str",
                    "expectedStateVersion": sync_state_ver
                },
                "onEvent": "ch-smoke-valid"
            }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("repo_pull with valid string onEvent on registered repo must succeed");
        assert_eq!(pull_str_val["hasConflicts"], json!(false));
        assert_eq!(
            pull_str_val["snapshot"]["headOid"],
            json!(sync_remote_oid_1)
        );
        sync_state_ver = pull_str_val["snapshot"]["stateVersion"]
            .as_u64()
            .expect("stateVersion after pull str");

        let sync_remote_oid_2 = sync_smoke_dual.commit_in_b(
            "smoke_sync_pull_2.txt",
            b"remote payload 2\n",
            "feat(b): sync channel smoke commit 2",
        );
        sync_smoke_dual
            .push_b()
            .expect("push sync_remote_oid_2 to bare remote");

        let pull_obj_val = dispatch_ipc_smoke(
            "repo_pull",
            json!({
                "request": {
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "branchName": "main",
                    "strategy": "rebase",
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-smoke-pull-obj",
                    "expectedStateVersion": sync_state_ver
                },
                "onEvent": { "channelId": "ch-smoke-obj" }
            }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("repo_pull with valid object onEvent on registered repo must succeed");
        assert_eq!(pull_obj_val["hasConflicts"], json!(false));
        assert_eq!(
            pull_obj_val["snapshot"]["headOid"],
            json!(sync_remote_oid_2)
        );

        // 正例 3：repo_push 携带合法字符串与合法对象 onEvent 真实推进裸远端 refs/heads/main
        let sync_local_oid_1 = sync_smoke_dual.commit_in_a(
            "smoke_sync_push_1.txt",
            b"local push payload 1\n",
            "feat(a): sync channel smoke push 1",
        );
        let snap_before_push_1 = dispatch_ipc_smoke(
            "repo_get_snapshot",
            json!({ "repoId": sync_repo_id }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("refresh snapshot before smoke push 1");
        sync_state_ver = snap_before_push_1["stateVersion"]
            .as_u64()
            .expect("stateVersion before smoke push 1");

        let push_str_val = dispatch_ipc_smoke(
            "repo_push",
            json!({
                "request": {
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "branchName": "main",
                    "setUpstream": false,
                    "publish": false,
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-smoke-push-str",
                    "expectedStateVersion": sync_state_ver
                },
                "onEvent": "ch-smoke-valid"
            }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("repo_push with valid string onEvent on registered repo must succeed");
        assert_eq!(push_str_val["rejectedNonFastForward"], json!(false));
        assert_eq!(
            sync_smoke_dual
                .remote()
                .ref_oid("refs/heads/main")
                .as_deref(),
            Some(sync_local_oid_1.as_str())
        );

        let sync_local_oid_2 = sync_smoke_dual.commit_in_a(
            "smoke_sync_push_2.txt",
            b"local push payload 2\n",
            "feat(a): sync channel smoke push 2",
        );
        let snap_before_push_2 = dispatch_ipc_smoke(
            "repo_get_snapshot",
            json!({ "repoId": sync_repo_id }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("refresh snapshot before smoke push 2");
        sync_state_ver = snap_before_push_2["stateVersion"]
            .as_u64()
            .expect("stateVersion before smoke push 2");

        let push_obj_val = dispatch_ipc_smoke(
            "repo_push",
            json!({
                "request": {
                    "repoId": sync_repo_id,
                    "remoteName": "origin",
                    "branchName": "main",
                    "setUpstream": false,
                    "publish": false,
                    "authMode": "nonInteractive",
                    "operationId": "op-11p-smoke-push-obj",
                    "expectedStateVersion": sync_state_ver
                },
                "onEvent": { "channelId": "ch-smoke-obj" }
            }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("repo_push with valid object onEvent on registered repo must succeed");
        assert_eq!(push_obj_val["rejectedNonFastForward"], json!(false));
        assert_eq!(
            sync_smoke_dual
                .remote()
                .ref_oid("refs/heads/main")
                .as_deref(),
            Some(sync_local_oid_2.as_str())
        );

        let closed_sync_smoke = dispatch_ipc_smoke(
            "repo_close",
            json!({ "repoId": sync_repo_id }),
            Some(smoke_sync_data_dir.clone()),
        )
        .await
        .expect("close sync channel smoke repo");
        assert_eq!(closed_sync_smoke, json!(true));

        // 正例 4：通过隔离 AppState 的 `*_with_sink_in_state` 验证 fetch / pull / push 真实发出有序帧与唯一 Completed 终态帧
        let sink_dual = DualCloneFixture::new("11p-smoke-sync-sink");
        let sink_data_dir = app_data_fixture.active_subdir("smoke-sync-sink");
        let sink_state = app_data_fixture.new_isolated_app_state(&sink_data_dir);

        let sink_snap_0 = commands::repo_open_in_state(
            &sink_state,
            sink_dual.clone_a_path().to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open sink_dual clone_a");
        let sink_repo_id = sink_snap_0.repo_id.clone();

        let sink_remote_oid = sink_dual.commit_in_b(
            "sink_remote.txt",
            b"sink remote payload\n",
            "feat(b): sink frame verification",
        );
        sink_dual
            .push_b()
            .expect("push sink_remote_oid to bare remote");

        let fetch_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let fetch_frames_cb = Arc::clone(&fetch_frames);
        let sink_fetch_resp = commands::repo_fetch_with_sink_in_state(
            &sink_state,
            FetchRequest {
                repo_id: sink_repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11p-sink-fetch".to_string(),
                expected_state_version: sink_snap_0.state_version,
            },
            move |frame| {
                fetch_frames_cb
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect("sink repo_fetch_with_sink_in_state must succeed");
        let captured_fetch = fetch_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_completed_sync_frames(
            &captured_fetch,
            "op-11p-sink-fetch",
            sink_fetch_resp.snapshot.state_version,
        );

        let pull_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let pull_frames_cb = Arc::clone(&pull_frames);
        let sink_pull_resp = commands::repo_pull_with_sink_in_state(
            &sink_state,
            PullRequest {
                repo_id: sink_repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11p-sink-pull".to_string(),
                expected_state_version: sink_fetch_resp.snapshot.state_version,
            },
            move |frame| {
                pull_frames_cb
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect("sink repo_pull_with_sink_in_state must succeed");
        assert_eq!(
            sink_pull_resp.snapshot.head_oid.as_deref(),
            Some(sink_remote_oid.as_str())
        );
        let captured_pull = pull_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_completed_sync_frames(
            &captured_pull,
            "op-11p-sink-pull",
            sink_pull_resp.snapshot.state_version,
        );

        let sink_local_oid = sink_dual.commit_in_a(
            "sink_local.txt",
            b"sink local payload\n",
            "feat(a): sink push verification",
        );
        let sink_snap_before_push =
            commands::repo_get_snapshot_in_state(&sink_state, sink_repo_id.clone())
                .await
                .expect("refresh sink snapshot before push");

        let push_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let push_frames_cb = Arc::clone(&push_frames);
        let sink_push_resp = commands::repo_push_with_sink_in_state(
            &sink_state,
            PushRequest {
                repo_id: sink_repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11p-sink-push".to_string(),
                expected_state_version: sink_snap_before_push.state_version,
            },
            move |frame| {
                push_frames_cb
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame);
            },
        )
        .await
        .expect("sink repo_push_with_sink_in_state must succeed");
        assert!(!sink_push_resp.rejected_non_fast_forward);
        assert_eq!(
            sink_dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(sink_local_oid.as_str())
        );
        let captured_push = push_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert_completed_sync_frames(
            &captured_push,
            "op-11p-sink-push",
            sink_push_resp.snapshot.state_version,
        );

        assert!(commands::repo_close_in_state(&sink_state, sink_repo_id)
            .await
            .expect("close sink sync repo"));

        // 5c-2. 已实现 11A.3 的 repo_clone 在合法字符串/对象 onEvent 与本地裸远端下经隔离 dispatch_ipc_smoke 成功交付并严格验证必填字段与关仓回收
        let smoke_clone_dual = DualCloneFixture::new("11p-smoke-clone");
        let smoke_clone_tmp = ExclusiveTempDir::new_or_panic("turret-11p-smoke-clone-out");
        let smoke_data_dir = app_data_fixture.active_subdir("smoke-clone-app-data");
        for (idx, ok_on_event) in [
            json!("ch-smoke-valid"),
            json!({ "channelId": "ch-smoke-obj" }),
        ]
        .into_iter()
        .enumerate()
        {
            let dest_dir = smoke_clone_tmp.path().join(format!("dest-{idx}"));
            let ok_clone_val = dispatch_ipc_smoke(
                "repo_clone",
                json!({
                    "request": {
                        "remoteUrl": smoke_clone_dual.remote().file_url(),
                        "targetPath": dest_dir.to_string_lossy(),
                        "branch": "main",
                        "authMode": "nonInteractive",
                        "operationId": format!("op-11p-smoke-clone-{idx}")
                    },
                    "onEvent": ok_on_event
                }),
                Some(smoke_data_dir.clone()),
            )
            .await
            .expect("valid onEvent repo_clone via isolated dispatch_ipc_smoke must succeed");
            assert_eq!(ok_clone_val["terminalKind"], json!("completed"));
            assert_eq!(ok_clone_val["cleanupStatus"], json!("NotNeeded"));
            assert!(ok_clone_val["retainedTempPath"].is_null());
            let cloned_repo_id = ok_clone_val["repoId"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .expect("completed smoke repo_clone must return non-empty repoId")
                .to_string();
            assert!(
                ok_clone_val["worktreePath"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
                "completed smoke repo_clone must return worktreePath"
            );
            assert!(dest_dir.join(".git").is_dir());

            let closed = dispatch_ipc_smoke(
                "repo_close",
                json!({ "repoId": cloned_repo_id }),
                Some(smoke_data_dir.clone()),
            )
            .await
            .expect("close cloned repo in same isolated smoke AppState");
            assert_eq!(closed, json!(true));

            let closed_again = dispatch_ipc_smoke(
                "repo_close",
                json!({ "repoId": cloned_repo_id }),
                Some(smoke_data_dir.clone()),
            )
            .await
            .expect("idempotent second repo_close in isolated smoke AppState");
            assert_eq!(closed_again, json!(false));
        }

        // 5d. `dispatch_ipc_smoke("repo_get_diff")` 拒收缺失 commitOid 的 Commit 基准 Diff 请求
        let mut missing_commit_diff = golden["commitDiffRequests"][0].clone();
        missing_commit_diff
            .as_object_mut()
            .expect("commitDiffRequests[0] object")
            .remove("commitOid");
        let diff_err = dispatch_ipc_smoke(
            "repo_get_diff",
            json!({ "request": missing_commit_diff }),
            Some(smoke_data_dir.clone()),
        )
        .await
        .expect_err("repo_get_diff with Commit basis and missing commitOid must fail");
        assert_eq!(diff_err.code, AppErrorCode::InvalidInput);

        // 5e. `dispatch_ipc_smoke("repo_set_identity")` 拒收携带 userSigningKey 的越权字段负载
        let id_err = dispatch_ipc_smoke(
            "repo_set_identity",
            json!({ "request": bad_identity_req }),
            Some(smoke_data_dir.clone()),
        )
        .await
        .expect_err("repo_set_identity with userSigningKey must fail deserialization");
        assert_eq!(id_err.code, AppErrorCode::SerializationError);

        // 5f. R1-P0-02 + P2-03：同一隔离 app_data_dir 复用的 10 个 11A 命令全量正反向 smoke 校验
        let smoke_11a_dir = app_data_fixture.active_subdir("smoke-11a-all-10");

        // (1) bookmarks_list + (2) bookmarks_mutate 正反向
        let bm_init = dispatch_ipc_smoke("bookmarks_list", json!({}), Some(smoke_11a_dir.clone()))
            .await
            .expect("smoke bookmarks_list initial");
        assert!(bm_init["schemaVersion"].as_u64().is_some_and(|v| v >= 1));

        let bm_bad = dispatch_ipc_smoke(
            "bookmarks_mutate",
            json!({
                "request": {
                    "kind": "addBookmark",
                    "name": "   ",
                    "worktreePath": "   ",
                    "folderId": null
                }
            }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect_err("smoke bookmarks_mutate blank addBookmark must fail");
        assert_eq!(bm_bad.code, AppErrorCode::InvalidInput);

        let bm_created = dispatch_ipc_smoke(
            "bookmarks_mutate",
            json!({
                "request": {
                    "kind": "createFolder",
                    "name": "Smoke Folder",
                    "parentId": null
                }
            }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke bookmarks_mutate createFolder");
        let smoke_folder_id = bm_created["folders"][0]["id"]
            .as_str()
            .expect("created smoke folder id")
            .to_string();
        let bm_removed = dispatch_ipc_smoke(
            "bookmarks_mutate",
            json!({
                "request": {
                    "kind": "removeFolder",
                    "folderId": smoke_folder_id
                }
            }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke bookmarks_mutate removeFolder");
        assert_eq!(bm_removed["folders"], json!([]));

        // (3) window_focus_or_open_repo 正反向 + 同一隔离 AppState 下 bookmarks_list 可见最近记录
        let focus_bad = dispatch_ipc_smoke(
            "window_focus_or_open_repo",
            json!({
                "request": {
                    "path": smoke_clone_tmp.path().join("no-such-repo").to_string_lossy(),
                    "preferredWindowLabel": null,
                    "requestId": "req-smoke-focus-bad"
                }
            }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect_err("smoke window_focus_or_open_repo missing path must fail");
        assert_eq!(focus_bad.code, AppErrorCode::InvalidInput);

        let focus_ok = dispatch_ipc_smoke(
            "window_focus_or_open_repo",
            json!({
                "request": {
                    "path": smoke_clone_dual.clone_a_path().to_string_lossy(),
                    "preferredWindowLabel": "win-smoke-11a",
                    "requestId": "req-smoke-focus-ok"
                }
            }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke window_focus_or_open_repo open valid repo");
        assert_eq!(focus_ok["outcome"], json!("OpenedNew"));
        assert_eq!(focus_ok["windowLabel"], json!("win-smoke-11a"));
        assert!(focus_ok["snapshot"].is_object());
        let smoke_repo_id = focus_ok["repoId"]
            .as_str()
            .expect("smoke focus repoId")
            .to_string();

        let bm_after_open =
            dispatch_ipc_smoke("bookmarks_list", json!({}), Some(smoke_11a_dir.clone()))
                .await
                .expect("smoke bookmarks_list sees recents from same isolated AppState");
        assert!(
            bm_after_open["recents"]
                .as_array()
                .is_some_and(|arr| !arr.is_empty()),
            "same isolated smoke AppState must reflect recent repo written by window_focus_or_open_repo"
        );

        // (4) repo_list_refs 正反向
        let refs_ok = dispatch_ipc_smoke(
            "repo_list_refs",
            json!({ "request": { "repoId": smoke_repo_id } }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke repo_list_refs positive");
        assert_eq!(refs_ok["repoId"], json!(smoke_repo_id));
        assert!(refs_ok["localBranches"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()));
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_list_refs",
                json!({ "request": { "repoId": "smoke-unregistered" } }),
                Some(smoke_11a_dir.clone()),
            )
            .await
            .expect_err("smoke repo_list_refs unregistered must fail")
            .code,
            AppErrorCode::InvalidInput
        );

        // (5) repo_list_history 正反向
        let history_ok = dispatch_ipc_smoke(
            "repo_list_history",
            json!({
                "request": {
                    "repoId": smoke_repo_id,
                    "refName": "refs/heads/main",
                    "cursor": null,
                    "limit": 5,
                    "requestId": "req-smoke-hist-ok"
                }
            }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke repo_list_history positive");
        let smoke_head_oid = history_ok["entries"][0]["oid"]
            .as_str()
            .expect("smoke history head oid")
            .to_string();
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_list_history",
                json!({
                    "request": {
                        "repoId": smoke_repo_id,
                        "refName": null,
                        "cursor": null,
                        "limit": 0,
                        "requestId": "req-smoke-hist-bad"
                    }
                }),
                Some(smoke_11a_dir.clone()),
            )
            .await
            .expect_err("smoke repo_list_history limit=0 must fail")
            .code,
            AppErrorCode::InvalidInput
        );

        // (6) repo_get_commit_detail 正反向
        let detail_ok = dispatch_ipc_smoke(
            "repo_get_commit_detail",
            json!({
                "request": {
                    "repoId": smoke_repo_id,
                    "commitOid": smoke_head_oid,
                    "parentOid": null,
                    "requestId": "req-smoke-detail-ok"
                }
            }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke repo_get_commit_detail positive");
        assert_eq!(detail_ok["commitOid"], json!(smoke_head_oid));
        assert!(detail_ok["files"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()));
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_get_commit_detail",
                json!({
                    "request": {
                        "repoId": "smoke-unregistered",
                        "commitOid": smoke_head_oid,
                        "parentOid": null,
                        "requestId": "req-smoke-detail-bad"
                    }
                }),
                Some(smoke_11a_dir.clone()),
            )
            .await
            .expect_err("smoke repo_get_commit_detail unregistered must fail")
            .code,
            AppErrorCode::InvalidInput
        );

        // (7) repo_get_amend_baseline 正反向
        let amend_ok = dispatch_ipc_smoke(
            "repo_get_amend_baseline",
            json!({ "request": { "repoId": smoke_repo_id } }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke repo_get_amend_baseline positive");
        assert_eq!(amend_ok["headOid"], json!(smoke_head_oid));
        assert_eq!(amend_ok["isPushedToUpstream"], json!(true));
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_get_amend_baseline",
                json!({ "request": { "repoId": "smoke-unregistered" } }),
                Some(smoke_11a_dir.clone()),
            )
            .await
            .expect_err("smoke repo_get_amend_baseline unregistered must fail")
            .code,
            AppErrorCode::InvalidInput
        );

        // (8) repo_init 正反向
        let smoke_init_dir = smoke_clone_tmp.path().join("smoke-init-repo");
        let init_ok = dispatch_ipc_smoke(
            "repo_init",
            json!({
                "request": {
                    "targetPath": smoke_init_dir.to_string_lossy(),
                    "defaultBranch": "main",
                    "operationId": "op-smoke-init-ok"
                }
            }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke repo_init positive");
        assert_eq!(init_ok["defaultBranch"], json!("main"));
        let smoke_init_repo_id = init_ok["repoId"]
            .as_str()
            .expect("smoke init repoId")
            .to_string();
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_close",
                json!({ "repoId": smoke_init_repo_id }),
                Some(smoke_11a_dir.clone()),
            )
            .await
            .expect("close smoke init repo"),
            json!(true)
        );
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_init",
                json!({
                    "request": {
                        "targetPath": "   ",
                        "defaultBranch": null,
                        "operationId": "op-smoke-init-bad"
                    }
                }),
                Some(smoke_11a_dir.clone()),
            )
            .await
            .expect_err("smoke repo_init blank path must fail")
            .code,
            AppErrorCode::InvalidInput
        );

        // (9) repo_clone_cancel 正反向（repo_clone 正反向已在 5c / 5c-2 完整覆盖）
        let cancel_ok = dispatch_ipc_smoke(
            "repo_clone_cancel",
            json!({ "request": { "operationId": "op-smoke-cancel-unknown" } }),
            Some(smoke_11a_dir.clone()),
        )
        .await
        .expect("smoke repo_clone_cancel idempotent unknown");
        assert_eq!(cancel_ok["accepted"], json!(false));
        assert_eq!(cancel_ok["alreadyTerminal"], json!(true));
        assert_eq!(cancel_ok["cleanupStatus"], json!("NotNeeded"));
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_clone_cancel",
                json!({ "request": { "operationId": "   " } }),
                Some(smoke_11a_dir.clone()),
            )
            .await
            .expect_err("smoke repo_clone_cancel blank operationId must fail")
            .code,
            AppErrorCode::InvalidInput
        );

        // 关闭在 smoke_11a_dir 中打开的仓库
        assert_eq!(
            dispatch_ipc_smoke(
                "repo_close",
                json!({ "repoId": smoke_repo_id }),
                Some(smoke_11a_dir.clone()),
            )
            .await
            .expect("close smoke_11a_dir repo"),
            json!(true)
        );
    });

    app_data_fixture.assert_isolated_unchanged();
}

#[test]
fn wave_11p_multi_repo_window_stub_dedup_concurrency_and_cleanup() {
    let dual = DualCloneFixture::new("window-stub");
    let stub = MultiRepoWindowStub::new();

    // 1. P2-06：先用 preferred_window_label 占用默认序列标签 repo-window-1 / repo-window-2，
    // 验证自动分配窗口标签时循环查重跳过已占用标签，绝不碰撞覆盖
    let pre_occupied_1 = stub
        .focus_or_open(&WindowFocusRequest {
            path: "/virtual/turret-pre-1".to_string(),
            preferred_window_label: Some("repo-window-1".to_string()),
            request_id: "req-pre-1".to_string(),
        })
        .expect("open pre-occupied repo-window-1");
    assert_eq!(pre_occupied_1.window_label, "repo-window-1");

    let pre_occupied_2 = stub
        .focus_or_open(&WindowFocusRequest {
            path: "/virtual/turret-pre-2".to_string(),
            preferred_window_label: Some("repo-window-2".to_string()),
            request_id: "req-pre-2".to_string(),
        })
        .expect("open pre-occupied repo-window-2");
    assert_eq!(pre_occupied_2.window_label, "repo-window-2");

    let auto_allocated = stub
        .focus_or_open(&WindowFocusRequest {
            path: "/virtual/turret-auto-3".to_string(),
            preferred_window_label: None,
            request_id: "req-auto-3".to_string(),
        })
        .expect("auto-allocated window label must skip occupied labels");
    assert_eq!(auto_allocated.outcome, WindowFocusOutcome::OpenedNew);
    assert_ne!(auto_allocated.window_label, "repo-window-1");
    assert_ne!(auto_allocated.window_label, "repo-window-2");
    assert_eq!(auto_allocated.window_label, "repo-window-3");
    assert_eq!(
        stub.window_label_for_repo(&pre_occupied_1.repo_id)
            .as_deref(),
        Some("repo-window-1")
    );
    assert_eq!(
        stub.window_label_for_repo(&pre_occupied_2.repo_id)
            .as_deref(),
        Some("repo-window-2")
    );
    assert!(stub.close_window(&pre_occupied_1.window_label));
    assert!(stub.close_window(&pre_occupied_2.window_label));
    assert!(stub.close_window(&auto_allocated.window_label));
    assert_eq!(stub.active_window_count(), 0);
    assert_eq!(stub.active_subscription_count(), 0);

    // 2. 新仓开窗分配独立 window_label 与 repo_id
    let open_a = stub
        .focus_or_open(&WindowFocusRequest {
            path: dual.clone_a_path().to_string_lossy().into_owned(),
            preferred_window_label: Some("win-alpha".to_string()),
            request_id: "req-a-1".to_string(),
        })
        .expect("open clone-a");
    assert_eq!(open_a.outcome, WindowFocusOutcome::OpenedNew);
    assert_eq!(open_a.window_label, "win-alpha");
    assert_eq!(stub.active_window_count(), 1);
    assert_eq!(stub.active_subscription_count(), 1);

    // 3. 同仓路径别名（子文件、`.git` 目录、`.git/refs`、`..` 别名）全部归并并聚焦已有窗口
    let aliases = [
        dual.clone_a_path().join("README.md"),
        dual.clone_a_path().join(".git"),
        dual.clone_a_path().join(".git").join("refs"),
        dual.clone_a_path().join(".git").join(".."),
    ];
    for (idx, alias) in aliases.iter().enumerate() {
        let focused = stub
            .focus_or_open(&WindowFocusRequest {
                path: alias.to_string_lossy().into_owned(),
                preferred_window_label: Some(format!("ignored-win-{idx}")),
                request_id: format!("req-a-alias-{idx}"),
            })
            .expect("alias focus must succeed");
        assert_eq!(focused.outcome, WindowFocusOutcome::FocusedExisting);
        assert_eq!(focused.window_label, open_a.window_label);
        assert_eq!(focused.repo_id, open_a.repo_id);
        assert_eq!(
            focused.canonical_git_dir_path,
            open_a.canonical_git_dir_path
        );
    }
    assert_eq!(stub.active_window_count(), 1);
    assert_eq!(
        stub.focus_count_for_window(&open_a.window_label),
        1 + aliases.len() as u64
    );

    // 4. P2-06：并发打开占位与 `complete_open` / `abort_open` 严格 `request_id` 归属校验
    let reserve_b1 = stub
        .reserve_opening(&WindowFocusRequest {
            path: dual.clone_b_path().to_string_lossy().into_owned(),
            preferred_window_label: Some("win-beta".to_string()),
            request_id: "req-b-1".to_string(),
        })
        .expect("first reserve_opening on clone-b wins opening right");
    assert_eq!(reserve_b1.outcome, WindowFocusOutcome::OpenedNew);
    assert_eq!(reserve_b1.window_label, "win-beta");
    assert_ne!(reserve_b1.repo_id, open_a.repo_id);
    assert_eq!(stub.opening_reservation_count(), 1);
    assert_eq!(stub.active_window_count(), 1);

    let concurrent_b2 = stub
        .focus_or_open(&WindowFocusRequest {
            path: dual
                .clone_b_path()
                .join(".git")
                .to_string_lossy()
                .into_owned(),
            preferred_window_label: None,
            request_id: "req-b-2".to_string(),
        })
        .expect("concurrent request during opening returns ReservedConcurrent");
    assert_eq!(
        concurrent_b2.outcome,
        WindowFocusOutcome::ReservedConcurrent
    );
    assert_eq!(concurrent_b2.window_label, reserve_b1.window_label);
    assert_eq!(concurrent_b2.repo_id, reserve_b1.repo_id);

    // 错配 request_id 调用 complete_open / abort_open 均必须拒绝，且占位保持原样
    assert!(
        stub.complete_open(&reserve_b1.repo_id, "req-b-wrong", None)
            .is_err(),
        "complete_open with mismatched request_id must be rejected"
    );
    assert!(
        stub.abort_open(&dual.clone_b_path().to_string_lossy(), "req-b-wrong")
            .is_err(),
        "abort_open with mismatched request_id must be rejected"
    );
    assert_eq!(stub.opening_reservation_count(), 1);
    assert_eq!(stub.active_window_count(), 1);

    // 使用正确归属 request_id 回收占位
    let aborted = stub
        .abort_open(&dual.clone_b_path().to_string_lossy(), "req-b-1")
        .expect("abort_open with matching request_id must release reservation");
    assert!(aborted);
    assert_eq!(stub.opening_reservation_count(), 0);
    assert!(stub.window_label_for_repo(&reserve_b1.repo_id).is_none());

    // 回收后旧 request_id 再次调用 abort_open / complete_open 必须拒绝
    assert!(
        stub.abort_open(&dual.clone_b_path().to_string_lossy(), "req-b-1")
            .is_err(),
        "stale request_id repeating abort_open must be rejected"
    );
    assert!(
        stub.complete_open(&dual.clone_b_path().to_string_lossy(), "req-b-1", None)
            .is_err(),
        "stale request_id calling complete_open must be rejected"
    );

    // 重新占位后，旧请求 req-b-1 绝不能误撤或误提交新请求 req-b-retry 的槽位
    let retry_b = stub
        .reserve_opening(&WindowFocusRequest {
            path: dual.clone_b_path().to_string_lossy().into_owned(),
            preferred_window_label: Some("win-beta-retry".to_string()),
            request_id: "req-b-retry".to_string(),
        })
        .expect("retry reserve_opening after failure must succeed");
    assert_eq!(retry_b.outcome, WindowFocusOutcome::OpenedNew);
    assert_eq!(retry_b.window_label, "win-beta-retry");

    assert!(
        stub.abort_open(&retry_b.repo_id, "req-b-1").is_err(),
        "stale req-b-1 must not abort newer req-b-retry reservation"
    );
    assert!(
        stub.complete_open(&retry_b.repo_id, "req-b-1", None)
            .is_err(),
        "stale req-b-1 must not complete newer req-b-retry reservation"
    );

    let completed_b = stub
        .complete_open(&retry_b.repo_id, "req-b-retry", None)
        .expect("complete_open with matching request_id promotes reservation to Open");
    assert_eq!(completed_b.outcome, WindowFocusOutcome::OpenedNew);
    assert_eq!(stub.opening_reservation_count(), 0);
    assert_eq!(stub.active_window_count(), 2);
    assert_eq!(stub.active_subscription_count(), 2);

    // 5. `close_window` 与 `close_repo` 彻底释放槽位与订阅句柄
    assert!(stub.close_window(&open_a.window_label));
    assert!(!stub.close_window(&open_a.window_label));
    assert_eq!(stub.active_window_count(), 1);
    assert_eq!(stub.active_subscription_count(), 1);

    assert!(stub.close_repo(&retry_b.repo_id));
    assert!(!stub.close_repo(&retry_b.repo_id));
    assert_eq!(stub.active_window_count(), 0);
    assert_eq!(stub.active_subscription_count(), 0);
}

#[test]
fn wave_11p_bare_remote_and_dual_clone_fixtures_end_to_end() {
    // 1. 验证 BareRemoteFixture 真实创建、HOME/XDG_CONFIG_HOME 隔离与 Drop 干净回收
    let bare_root_path = {
        let bare = BareRemoteFixture::new("standalone");
        assert!(bare.path().join("HEAD").is_file());
        assert!(bare.path().join("objects").is_dir());
        assert!(bare.path().join("refs").is_dir());
        assert!(bare.file_url().starts_with("file://"));
        assert_eq!(bare.default_branch(), "main");
        assert!(bare.isolated_home_dir().starts_with(bare.root_dir()));
        assert!(bare.isolated_xdg_config_home().starts_with(bare.root_dir()));
        let bare_cmd = bare.git_command(&["status"]);
        assert_cmd_env_path(&bare_cmd, "HOME", bare.isolated_home_dir());
        assert_cmd_env_path(
            &bare_cmd,
            "XDG_CONFIG_HOME",
            bare.isolated_xdg_config_home(),
        );
        bare.root_dir().to_path_buf()
    };
    assert!(
        !bare_root_path.exists(),
        "BareRemoteFixture temp root must be cleaned on Drop: {}",
        bare_root_path.display()
    );

    // 2. 验证 DualCloneFixture 全部场景、环境隔离、P2-08 `--porcelain` 非快进拒推与 Drop 回收
    let (remote_root, work_root) = {
        let dual = DualCloneFixture::new("e2e");
        assert!(dual.isolated_home_dir().starts_with(dual.work_root()));
        assert!(dual
            .isolated_xdg_config_home()
            .starts_with(dual.work_root()));
        let dual_cmd = dual.git_command(CloneSide::CloneA, &["status"]);
        assert_cmd_env_path(&dual_cmd, "HOME", dual.isolated_home_dir());
        assert_cmd_env_path(
            &dual_cmd,
            "XDG_CONFIG_HOME",
            dual.isolated_xdg_config_home(),
        );

        let initial_a = dual.head_oid(CloneSide::CloneA);
        let initial_b = dual.head_oid(CloneSide::CloneB);
        assert_eq!(initial_a, initial_b);
        assert_eq!(
            dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(initial_a.as_str())
        );

        // 同时间戳提交（校验同秒时间戳精确落盘且顺序稳定）
        let same_ts = 1_725_000_000_i64;
        let ts_c1 = dual.commit_with_timestamp(
            CloneSide::CloneA,
            "same_ts_1.txt",
            b"first same-ts commit\n",
            "chore: same timestamp #1",
            same_ts,
        );
        let ts_c2 = dual.commit_with_timestamp(
            CloneSide::CloneA,
            "same_ts_2.txt",
            b"second same-ts commit\n",
            "chore: same timestamp #2",
            same_ts,
        );
        assert_ne!(ts_c1, ts_c2);
        let log_out = dual
            .git_command(CloneSide::CloneA, &["log", "-n", "2", "--format=%H:%ct"])
            .output()
            .expect("git log same timestamp commits");
        assert!(log_out.status.success());
        let log_lines: Vec<String> = String::from_utf8_lossy(&log_out.stdout)
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            log_lines,
            vec![format!("{ts_c2}:{same_ts}"), format!("{ts_c1}:{same_ts}")]
        );

        // 双 parent 合并提交
        let (merge_oid, parents) = dual.create_merge_commit_in_a(
            "feat/m11-merge",
            "merge_branch_file.txt",
            b"from feature branch\n",
            "merge_main_file.txt",
            b"from main branch\n",
            "merge: integrate feat/m11-merge",
        );
        assert_eq!(merge_oid, dual.head_oid(CloneSide::CloneA));
        assert_eq!(parents.len(), 2);

        // 同步到远端与 clone_b，建立洁净基线后再测 ahead/behind
        dual.push_a().expect("push merge history to bare remote");
        dual.fetch_b();
        let reset_b = dual
            .git_command(CloneSide::CloneB, &["reset", "--hard", "origin/main"])
            .output()
            .expect("reset clone-b to origin/main");
        assert!(reset_b.status.success());

        let ab = dual.setup_ahead_behind(2, 1);
        assert_eq!(ab.a_commits.len(), 2);
        assert_eq!(ab.b_commits.len(), 1);
        assert_eq!(ab.ahead, 2);
        assert_eq!(ab.behind, 1);
        assert_eq!(
            dual.rev_list_ahead_behind(CloneSide::CloneA, "HEAD", "origin/main"),
            (2, 1)
        );

        // P2-08：独立夹具验证双端分叉，`git push --porcelain` 明确包含 rejected / non-fast-forward 且远端 OID 未变
        let conflict_dual = DualCloneFixture::new("conflict");
        let conflict_setup = conflict_dual.setup_diverged_conflict("conflict_target.txt");
        assert_ne!(conflict_setup.local_a_oid, conflict_setup.remote_b_oid);
        assert_ne!(conflict_setup.local_a_oid, conflict_setup.base_oid);
        assert_eq!(
            conflict_dual.rev_list_ahead_behind(CloneSide::CloneA, "HEAD", "origin/main"),
            (1, 1)
        );

        let remote_main_before = conflict_dual
            .remote()
            .ref_oid("refs/heads/main")
            .expect("remote refs/heads/main must exist before push");
        assert_eq!(remote_main_before, conflict_setup.remote_b_oid);

        let push_rejected = conflict_dual.push_a_porcelain().expect_err(
            "non-fast-forward git push --porcelain must be rejected on diverged branch",
        );
        assert!(!push_rejected.status.success());
        let push_stdout = String::from_utf8_lossy(&push_rejected.stdout);
        let push_stderr = String::from_utf8_lossy(&push_rejected.stderr);
        let push_combined = format!("{push_stdout}\n{push_stderr}");
        assert!(
            push_stdout.contains("rejected") && push_combined.contains("non-fast-forward"),
            "git push --porcelain rejection must report rejected & non-fast-forward:\nstdout: {push_stdout}\nstderr: {push_stderr}"
        );
        assert_eq!(
            conflict_dual.remote().ref_oid("refs/heads/main").as_deref(),
            Some(remote_main_before.as_str()),
            "remote refs/heads/main OID must remain unchanged after rejected non-fast-forward push"
        );

        let pull_conflict = conflict_dual
            .pull_a_merge()
            .expect_err("pull_a_merge on conflicting same-line edits must fail with conflict");
        assert!(!pull_conflict.status.success());
        let conflict_text =
            fs::read_to_string(conflict_dual.clone_a_path().join(&conflict_setup.file_path))
                .expect("read conflicted file");
        assert!(
            conflict_text.contains("<<<<<<<") && conflict_text.contains(">>>>>>>"),
            "conflicted file must contain standard Git conflict markers"
        );

        (
            dual.remote().root_dir().to_path_buf(),
            dual.work_root().to_path_buf(),
        )
    };

    assert!(
        !remote_root.exists(),
        "DualCloneFixture remote root must be cleaned on Drop"
    );
    assert!(
        !work_root.exists(),
        "DualCloneFixture work root must be cleaned on Drop"
    );
}

#[test]
fn wave_11p_slow_transport_progress_replay_cancel_and_cleanup() {
    // 1. P2-01 & P2-02：直接测试生产 `turret_lib::ipc::CloneProgressStreamAccumulator`（new / push_chunk / push_bytes / finish）
    let mut chunk_acc = CloneProgressStreamAccumulator::new();
    let mut all_frames = Vec::new();
    for chunk in SlowTransportFixture::progress_replay_chunks_with_cr_and_splits() {
        all_frames.extend(chunk_acc.push_chunk(chunk));
    }
    all_frames.extend(chunk_acc.finish());
    assert!(chunk_acc.finish().is_empty());

    for expected_phase in [
        ClonePhase::Enumerating,
        ClonePhase::Counting,
        ClonePhase::Compressing,
        ClonePhase::Receiving,
        ClonePhase::Resolving,
        ClonePhase::CheckingOut,
    ] {
        assert!(
            all_frames.iter().any(|item| item.phase == expected_phase),
            "replayed progress frames missing phase {expected_phase:?}: {all_frames:?}"
        );
    }
    assert!(
        all_frames
            .iter()
            .any(|item| item.phase == ClonePhase::Receiving && item.percent == Some(42)),
        "split chunk 'Receiving objects:  4' + '2%' must reassemble cleanly: {all_frames:?}"
    );

    // 生产 `push_bytes` 跨任意 UTF-8 多字节字符边界分片重组验证
    let utf8_stream = concat!(
        "Cloning into '/tmp/测试仓库-流式分片'...\n",
        "remote: Counting objects:  50% (10/20)\r",
        "Receiving objects:  75% (75/100)\r",
        "Updating files: 100% (10/10), done."
    );
    let mut byte_acc = CloneProgressStreamAccumulator::new();
    let mut byte_frames = Vec::new();
    for slice in utf8_stream.as_bytes().chunks(2) {
        byte_frames.extend(byte_acc.push_bytes(slice));
    }
    byte_frames.extend(byte_acc.finish());
    assert_eq!(byte_frames.len(), 4);
    assert_eq!(byte_frames[0].phase, ClonePhase::Preparing);
    assert!(byte_frames[0]
        .message
        .as_deref()
        .unwrap_or("")
        .contains("测试仓库-流式分片"));
    assert_eq!(byte_frames[1].phase, ClonePhase::Counting);
    assert_eq!(byte_frames[1].percent, Some(50));
    assert_eq!(byte_frames[2].phase, ClonePhase::Receiving);
    assert_eq!(byte_frames[2].percent, Some(75));
    assert_eq!(byte_frames[3].phase, ClonePhase::CheckingOut);
    assert_eq!(byte_frames[3].percent, Some(100));

    // P2-02：生产 `parse_git_clone_progress_chunk` 畸形负例（-1% (1/100)、100% (0/0)、received > total、越界整数）严格拒绝
    for malformed in [
        "Receiving objects: -1% (1/100)",
        "Receiving objects: 100% (0/0)",
        "Receiving objects: 0% (0/0)",
        "Receiving objects: 50% (101/100)",
        "Receiving objects: 101% (100/100)",
        "Receiving objects: +20% (20/100)",
        "Receiving objects: abc50% (50/100)",
        "Receiving objects: 50%",
        "Receiving objects: 50% (9007199254740992/9007199254740992)",
    ] {
        assert!(
            parse_git_clone_progress_chunk(malformed).is_empty(),
            "malformed clone progress chunk must be rejected: {malformed:?}"
        );
    }

    // 无百分比未知总量样本绝不伪造百分比
    for sample in SlowTransportFixture::unknown_total_progress_samples() {
        let frames = parse_git_clone_progress_chunk(sample);
        assert!(
            !frames.is_empty(),
            "unknown-total sample '{sample}' should produce a parsed phase"
        );
        for frame in &frames {
            assert_eq!(
                frame.percent, None,
                "unknown-total sample '{sample}' must never fabricate percent: {frame:?}"
            );
        }
    }

    // 2. P1-03 & P1-04：目录保护、归属校验、外来文件保留为 RetainedUncertain 与真实慢 Clone 整树取消
    let rt = build_current_thread_rt();
    let (slow_remote_root, slow_work_root) = {
        let slow = SlowTransportFixture::new("probe");

        // 2a. P1-03：拒绝非法 target_name（`..`、`/`、`\`、绝对路径、多段路径、空串等）
        for bad_name in [
            "",
            "   ",
            ".",
            "..",
            "../escape",
            "sub/dir",
            r"sub\dir",
            "/abs/target",
            r"C:\abs\target",
            "C:drive",
            "bad\nname",
        ] {
            assert!(
                validate_single_normal_target_name(bad_name).is_err(),
                "invalid target_name '{bad_name}' must be rejected"
            );
            assert!(
                slow.allocate_owned_staging_dir(bad_name, "op-bad-name")
                    .is_err(),
                "allocate_owned_staging_dir must reject '{bad_name}'"
            );
        }

        // 2b. P1-03：已有目标目录哨兵保护（直接拒绝失败，绝不 remove_dir_all(&target_dir)）
        let sentinel_dir = slow.work_root().join("existing-sentinel-target");
        let sentinel_file = sentinel_dir.join("sentinel.txt");
        let sentinel_bytes = b"DO NOT DELETE EXISTING TARGET SENTINEL\n";
        fs::create_dir_all(&sentinel_dir).expect("create existing sentinel target dir");
        fs::write(&sentinel_file, sentinel_bytes).expect("write sentinel file");

        let existing_err = rt.block_on(slow.run_real_git_clone_probe(RealGitCloneProbeOptions {
            target_name: "existing-sentinel-target".to_string(),
            operation_id: "op-existing-target".to_string(),
            chunk_size: 4096,
            delay_per_chunk: Duration::from_millis(5),
            cancel_after_progress_observed: false,
            timeout: Duration::from_secs(10),
        }));
        assert!(
            existing_err.is_err(),
            "clone into already existing target_dir must fail"
        );
        assert!(
            sentinel_dir.is_dir(),
            "existing target_dir must remain intact"
        );
        assert_eq!(
            fs::read(&sentinel_file).expect("read sentinel file after rejected clone"),
            sentinel_bytes,
            "existing target_dir sentinel file must remain byte-for-byte untouched"
        );

        // 2c. P1-03：交付阶段目标目录并发出现时拒绝覆盖并保留哨兵
        let deliver_sentinel_bytes = b"CONCURRENTLY CREATED TARGET SENTINEL\n";
        let deliver_err = rt.block_on(slow.run_real_git_clone_probe_with_hooks(
            RealGitCloneProbeOptions {
                target_name: "concurrent-deliver-target".to_string(),
                operation_id: "op-concurrent-deliver".to_string(),
                chunk_size: 32 * 1024,
                delay_per_chunk: Duration::from_millis(1),
                cancel_after_progress_observed: false,
                timeout: Duration::from_secs(15),
            },
            Some(|target_dir: &Path| {
                fs::create_dir_all(target_dir).expect("simulate concurrent target creation");
                fs::write(target_dir.join("concurrent.txt"), deliver_sentinel_bytes)
                    .expect("write concurrent sentinel");
            }),
            None::<fn(&Path)>,
        ));
        assert!(
            deliver_err.is_err(),
            "delivery must refuse overwriting target directory created concurrently"
        );
        assert_eq!(
            fs::read(
                slow.work_root()
                    .join("concurrent-deliver-target")
                    .join("concurrent.txt")
            )
            .expect("read concurrent sentinel"),
            deliver_sentinel_bytes
        );

        // 2d. P1-03：归属错配与越界目录均拒绝清理并返回 RetainedUncertain
        let (_t_dir, owned_staging) = slow
            .allocate_owned_staging_dir("owner-check-target", "op-owner-valid")
            .expect("allocate owned staging dir");
        let (wrong_op_status, wrong_op_retained) =
            slow.cleanup_owned_staging_dir(&owned_staging, "op-owner-wrong");
        assert_eq!(wrong_op_status, CloneCleanupStatus::RetainedUncertain);
        assert!(wrong_op_retained.is_some());
        assert!(
            owned_staging.is_dir(),
            "staging dir with mismatched operation_id must be retained"
        );
        let (ok_clean_status, ok_clean_retained) =
            slow.cleanup_owned_staging_dir(&owned_staging, "op-owner-valid");
        assert_eq!(ok_clean_status, CloneCleanupStatus::Cleaned);
        assert!(ok_clean_retained.is_none());
        assert!(!owned_staging.exists());

        let outside_dir = ExclusiveTempDir::new_or_panic("turret-m11-outside-boundary");
        let outside_marker = outside_dir.path().join("keep-me.txt");
        fs::write(&outside_marker, b"outside").expect("write outside boundary sentinel");
        let (outside_status, outside_retained) =
            slow.cleanup_owned_staging_dir(outside_dir.path(), "op-any");
        assert_eq!(outside_status, CloneCleanupStatus::RetainedUncertain);
        assert!(outside_retained.is_some());
        assert!(
            outside_marker.is_file(),
            "directory outside work_root boundary must never be removed"
        );

        // 2e. P1-04：真实 `git clone --progress --no-local --upload-pack "python3 slow_upload_pack.py"` 正常完成
        let ok_res = rt
            .block_on(slow.run_real_git_clone_probe(RealGitCloneProbeOptions {
                target_name: "real-complete-target".to_string(),
                operation_id: "op-real-complete".to_string(),
                chunk_size: 32 * 1024,
                delay_per_chunk: Duration::from_millis(2),
                cancel_after_progress_observed: false,
                timeout: Duration::from_secs(20),
            }))
            .expect("real slow git clone complete probe must succeed");
        assert_eq!(ok_res.terminal_kinds, vec![CloneTerminalKind::Completed]);
        assert_eq!(ok_res.terminal_kind, CloneTerminalKind::Completed);
        assert_eq!(ok_res.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(ok_res.retained_temp_path.is_none());
        assert!(
            ok_res.started_marker_observed,
            "slow_upload_pack.py must write started.marker during real git clone"
        );
        assert!(!ok_res.any_process_still_alive);
        assert!(
            !ok_res.parsed_progress_frames.is_empty(),
            "real git clone --progress must emit parseable stderr progress: {}",
            ok_res.git_stderr
        );
        assert!(ok_res.target_dir.join(".git").is_dir());
        assert!(!ok_res.staging_dir.exists());
        assert_eq!(
            slow.read_target_head_oid(&ok_res.target_dir),
            slow.remote_head_oid()
        );

        // 2f. P1-04：真实慢速 Git Clone 观测到 started.marker 与真实 stderr 进度后经 ProcessRunner + CancellationToken 整树取消
        let cancel_res = rt
            .block_on(slow.run_real_git_clone_probe(RealGitCloneProbeOptions {
                target_name: "real-cancelled-target".to_string(),
                operation_id: "op-real-cancelled".to_string(),
                chunk_size: 1024,
                delay_per_chunk: Duration::from_millis(35),
                cancel_after_progress_observed: true,
                timeout: Duration::from_secs(20),
            }))
            .expect("real slow git clone cancel probe must execute cleanly");
        assert!(
            cancel_res.started_marker_observed,
            "cancel probe must observe slow_upload_pack.py started.marker before cancellation"
        );
        assert!(
            cancel_res.progress_observed_before_cancel,
            "cancel probe must observe real git clone --progress stderr output before cancellation:\n{}",
            cancel_res.git_stderr
        );
        assert!(cancel_res.wrapper_pid.is_some());
        assert!(cancel_res.upload_pack_pid.is_some());
        assert!(cancel_res.git_clone_pid.is_some());
        assert!(
            !cancel_res.any_process_still_alive,
            "all processes in cancelled git clone tree must exit with zero survivors"
        );
        assert_eq!(
            cancel_res.terminal_kinds,
            vec![CloneTerminalKind::Cancelled],
            "cancelled clone must produce a single unique terminal state"
        );
        assert_eq!(cancel_res.terminal_kind, CloneTerminalKind::Cancelled);
        assert_eq!(cancel_res.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(cancel_res.retained_temp_path.is_none());
        assert!(!cancel_res.staging_dir.exists());
        assert!(!cancel_res.target_dir.exists());
        assert!(
            !cancel_res.parsed_progress_frames.is_empty(),
            "cancelled real git clone must retain observed progress frames"
        );
        assert!(
            cancel_res.elapsed < Duration::from_secs(8),
            "process-tree cancellation must complete promptly, elapsed={:?}",
            cancel_res.elapsed
        );

        // 2g. P1-03：取消清理前检测到外来变动文件 -> 保留暂存目录并返回 RetainedUncertain 与 retained_temp_path
        let foreign_bytes = b"FOREIGN USER FILE WRITTEN INTO STAGING DIR\n";
        let uncertain_res = rt
            .block_on(slow.run_real_git_clone_probe_with_hooks(
                RealGitCloneProbeOptions {
                    target_name: "real-uncertain-target".to_string(),
                    operation_id: "op-real-uncertain".to_string(),
                    chunk_size: 1024,
                    delay_per_chunk: Duration::from_millis(35),
                    cancel_after_progress_observed: true,
                    timeout: Duration::from_secs(20),
                },
                None::<fn(&Path)>,
                Some(|staging_dir: &Path| {
                    fs::write(staging_dir.join("foreign_user_note.txt"), foreign_bytes)
                        .expect("inject foreign file into staging dir");
                }),
            ))
            .expect("real slow git clone uncertain-cleanup probe must execute cleanly");
        assert!(!uncertain_res.any_process_still_alive);
        assert_eq!(
            uncertain_res.terminal_kinds,
            vec![CloneTerminalKind::Cancelled]
        );
        assert_eq!(
            uncertain_res.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        assert!(
            uncertain_res.retained_temp_path.is_some(),
            "RetainedUncertain cleanup must report retained_temp_path"
        );
        assert!(
            uncertain_res.staging_dir.is_dir(),
            "staging dir containing foreign file must be retained on cancellation"
        );
        assert_eq!(
            fs::read(uncertain_res.staging_dir.join("foreign_user_note.txt"))
                .expect("read retained foreign file"),
            foreign_bytes
        );
        assert!(!uncertain_res.target_dir.exists());

        (
            slow.remote().root_dir().to_path_buf(),
            slow.work_root().to_path_buf(),
        )
    };

    assert!(
        !slow_remote_root.exists(),
        "SlowTransportFixture remote root must be cleaned on Drop"
    );
    assert!(
        !slow_work_root.exists(),
        "SlowTransportFixture work root must be cleaned on Drop"
    );
}

#[test]
fn wave_11p_isolated_git_config_local_only_and_zero_global_mutation() {
    // I-R2-P1-06：全程零访问真实宿主 `~/.gitconfig`，改用独立临时诱饵 `decoy-home/.gitconfig` 执行存在性、大小、mtime 与 SHA-256 只读审计
    let audit_tmp = ExclusiveTempDir::new_or_panic("turret-m11-audit-check");
    let decoy_home_dir = audit_tmp.path().join("decoy-home");
    fs::create_dir_all(&decoy_home_dir).expect("create isolated decoy home dir");
    let decoy_gitconfig_path = decoy_home_dir.join(".gitconfig");
    fs::write(
        &decoy_gitconfig_path,
        b"[user]\n\tname = Decoy Wave11P Sentinel\n\temail = decoy-11p@invalid.local\n",
    )
    .expect("write isolated decoy .gitconfig");
    let decoy_before = audit_gitconfig_file_readonly(&decoy_gitconfig_path)
        .expect("isolated decoy .gitconfig audit before test must succeed");

    // 校验审计辅助函数：不存在文件 -> Ok(exists=false)、存在文件 -> 哈希审计且 Debug 不泄露敏感原文、读异常 -> Err
    let missing_file = audit_tmp.path().join("missing.gitconfig");
    let missing_snap =
        audit_gitconfig_file_readonly(&missing_file).expect("missing file audit must succeed");
    assert!(!missing_snap.exists);
    assert!(missing_snap.sha256_hex.is_none());

    let secret_marker = "TOP_SECRET_HOST_GITCONFIG_VALUE_987654";
    let sample_file = audit_tmp.path().join("sample.gitconfig");
    fs::write(&sample_file, format!("[user]\n\tname = {secret_marker}\n"))
        .expect("write sample gitconfig");
    let sample_snap =
        audit_gitconfig_file_readonly(&sample_file).expect("sample file audit must succeed");
    assert!(sample_snap.exists);
    assert!(sample_snap.byte_len.is_some_and(|len| len > 0));
    assert!(sample_snap
        .sha256_hex
        .as_deref()
        .is_some_and(|hex| hex.len() == 64));
    assert!(
        !format!("{sample_snap:?}").contains(secret_marker),
        "HostGitConfigAuditSnapshot Debug output must never leak gitconfig content bytes"
    );

    let dir_as_file = audit_tmp.path().join("dir-not-file");
    fs::create_dir_all(&dir_as_file).expect("create dir for audit read-error check");
    assert!(
        audit_gitconfig_file_readonly(&dir_as_file).is_err(),
        "unreadable/non-file gitconfig audit must return Err instead of silent None"
    );

    let isolated_root = {
        let cfg = IsolatedGitConfigFixture::new("identity");

        // 校验 HOME 与 XDG_CONFIG_HOME 均隔离到夹具临时子目录
        assert!(cfg.isolated_home_dir().starts_with(cfg.root_dir()));
        assert!(cfg.isolated_xdg_config_home().starts_with(cfg.root_dir()));
        let probe_cmd = cfg.git_command(&["config", "--list"]);
        assert_cmd_env_path(&probe_cmd, "HOME", cfg.isolated_home_dir());
        assert_cmd_env_path(
            &probe_cmd,
            "XDG_CONFIG_HOME",
            cfg.isolated_xdg_config_home(),
        );

        let global_bytes_before = cfg.global_config_bytes();
        let global_text_before = cfg.global_config_text();
        assert!(global_text_before.contains("Global Turret User"));
        assert!(global_text_before.contains("global@turret.example"));

        // 1. 初始状态：单仓 `--local` 未设置，生效值继承自隔离全局配置
        assert_eq!(cfg.read_local_key("user.name"), None);
        assert_eq!(cfg.read_local_key("user.email"), None);
        assert_eq!(cfg.read_local_key("commit.gpgSign"), None);
        assert_eq!(
            cfg.read_global_key("user.name").as_deref(),
            Some("Global Turret User")
        );
        assert_eq!(
            cfg.read_effective_key("user.name").as_deref(),
            Some("Global Turret User")
        );
        assert_eq!(
            cfg.read_effective_key("user.email").as_deref(),
            Some("global@turret.example")
        );
        assert_eq!(
            cfg.read_effective_key("commit.gpgSign").as_deref(),
            Some("true")
        );

        // 2. 非白名单键严格拒绝写入或删除
        for forbidden in [
            "core.hooksPath",
            "credential.helper",
            "core.sshCommand",
            "user.signingKey",
        ] {
            assert!(
                cfg.write_local_identity_key(forbidden, "evil").is_err(),
                "must refuse writing non-allowlisted key '{forbidden}'"
            );
            assert!(
                cfg.unset_local_identity_key(forbidden).is_err(),
                "must refuse unsetting non-allowlisted key '{forbidden}'"
            );
        }

        // 3. 仅写单仓 `--local` 身份三键：生效值覆盖，隔离全局文件字节级零变动
        cfg.write_local_identity_key("user.name", "Local Repo Author")
            .expect("write local user.name");
        cfg.write_local_identity_key("user.email", "local@repo.turret")
            .expect("write local user.email");
        cfg.write_local_identity_key("commit.gpgSign", "false")
            .expect("write local commit.gpgSign");

        assert_eq!(
            cfg.read_local_key("user.name").as_deref(),
            Some("Local Repo Author")
        );
        assert_eq!(
            cfg.read_local_key("user.email").as_deref(),
            Some("local@repo.turret")
        );
        assert_eq!(
            cfg.read_local_key("commit.gpgSign").as_deref(),
            Some("false")
        );
        assert_eq!(
            cfg.read_effective_key("user.name").as_deref(),
            Some("Local Repo Author")
        );
        assert_eq!(
            cfg.read_effective_key("commit.gpgSign").as_deref(),
            Some("false")
        );
        assert_eq!(
            cfg.read_global_key("user.name").as_deref(),
            Some("Global Turret User")
        );
        assert_eq!(
            cfg.global_config_bytes(),
            global_bytes_before,
            "writing local repo identity must leave isolated global.gitconfig byte-identical"
        );

        // 4. 清除单仓覆盖项恢复继承，隔离全局文件依旧字节级零变动
        cfg.unset_local_identity_key("commit.gpgSign")
            .expect("unset local commit.gpgSign");
        cfg.unset_local_identity_key("user.name")
            .expect("unset local user.name");
        cfg.unset_local_identity_key("user.name")
            .expect("idempotent unset of absent local key must succeed");

        assert_eq!(cfg.read_local_key("commit.gpgSign"), None);
        assert_eq!(cfg.read_local_key("user.name"), None);
        assert_eq!(
            cfg.read_effective_key("commit.gpgSign").as_deref(),
            Some("true")
        );
        assert_eq!(
            cfg.read_effective_key("user.name").as_deref(),
            Some("Global Turret User")
        );
        assert_eq!(
            cfg.global_config_bytes(),
            global_bytes_before,
            "unsetting local repo identity must leave isolated global.gitconfig byte-identical"
        );

        cfg.root_dir().to_path_buf()
    };

    assert!(
        !isolated_root.exists(),
        "IsolatedGitConfigFixture temp root must be cleaned on Drop"
    );

    let decoy_after = audit_gitconfig_file_readonly(&decoy_gitconfig_path)
        .expect("isolated decoy .gitconfig audit after test must succeed");
    assert_eq!(
        decoy_after, decoy_before,
        "isolated decoy .gitconfig metadata and SHA-256 digest must remain unchanged"
    );
}

#[test]
fn c_r1_p0_02_branch_delete_expected_oid_contract_compatibility_and_validation() {
    // 1. 兼容旧载荷：省略 expectedOid 时反序列化为 None，重新序列化时省略该可选字段
    let legacy_json = json!({
        "repoId": "repo-11c-r2",
        "name": "feat/legacy",
        "force": true,
        "operationId": "op-legacy-del",
        "expectedStateVersion": 3
    });
    let parsed_legacy: BranchDeleteRequest =
        serde_json::from_value(legacy_json).expect("legacy BranchDeleteRequest must deserialize");
    assert_eq!(parsed_legacy.expected_oid, None);
    let reencoded_legacy =
        serde_json::to_value(&parsed_legacy).expect("serialize legacy BranchDeleteRequest");
    assert!(
        reencoded_legacy.get("expectedOid").is_none(),
        "None expected_oid must be omitted during serialization"
    );

    // 2. 合法 40 位 SHA-1 与 64 位 SHA-256 expectedOid 往返与校验通过
    let sha1_oid = "0123456789abcdef0123456789abcdef01234567";
    let sha256_oid = "0123456789ABCDEF0123456789ABCDEF0123456789abcdef0123456789abcdef";
    for valid_oid in [sha1_oid, sha256_oid] {
        ipc::validate_optional_commit_oid("expectedOid", Some(valid_oid))
            .expect("valid commit OID must pass");
        let req_json = json!({
            "repoId": "repo-11c-r2",
            "name": "refs/heads/feat/oid-bound",
            "force": true,
            "expectedOid": valid_oid,
            "operationId": "op-oid-del",
            "expectedStateVersion": 5
        });
        let parsed: BranchDeleteRequest =
            serde_json::from_value(req_json).expect("expectedOid BranchDeleteRequest must parse");
        assert_eq!(parsed.expected_oid.as_deref(), Some(valid_oid));
    }
    ipc::validate_optional_commit_oid("expectedOid", None).expect("None expectedOid must pass");

    // 3. 非法 expectedOid 一律返回 InvalidInput
    for bad_oid in [
        "",
        "   ",
        "abc123",
        "-0123456789abcdef0123456789abcdef0123456",
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        "0123456789abcdef0123456789abcdef01234567 ",
        "0123456789abcdef0123456789abcdef0123456700",
    ] {
        let err = ipc::validate_optional_commit_oid("expectedOid", Some(bad_oid))
            .expect_err("invalid expectedOid must be rejected");
        assert_eq!(
            err.code,
            AppErrorCode::InvalidInput,
            "expected InvalidInput for bad oid '{bad_oid}'"
        );
    }
}

#[test]
fn c_r1_p0_02_smoke_and_commands_branch_delete_enforce_full_ref_and_expected_oid() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime");

    rt.block_on(async {
        let isolated = IsolatedGitConfigFixture::new("turret-11p-cr1-p002");
        let app_data_guard =
            ExclusiveTempDir::new("turret-11p-cr1-p002-data").expect("create isolated app data");
        let app_data_dir = app_data_guard.path().to_path_buf();

        // 在隔离仓内关闭签名、创建 main 初始提交及未合并分支 feat/to-delete 并读取真实提交 OID
        let run_git = |args: &[&str]| -> String {
            let out = isolated
                .git_command(args)
                .env("GIT_AUTHOR_NAME", "Turret 11P Test")
                .env("GIT_AUTHOR_EMAIL", "11p@turret.local")
                .env("GIT_AUTHOR_DATE", "1700000000 +0000")
                .env("GIT_COMMITTER_NAME", "Turret 11P Test")
                .env("GIT_COMMITTER_EMAIL", "11p@turret.local")
                .env("GIT_COMMITTER_DATE", "1700000000 +0000")
                .output()
                .expect("run isolated git command");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        run_git(&["config", "--local", "commit.gpgsign", "false"]);
        run_git(&["config", "--local", "tag.gpgsign", "false"]);
        fs::write(isolated.repo_path().join("README.md"), b"# 11p test\n")
            .expect("write README.md");
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-m", "chore: initial commit"]);

        run_git(&["checkout", "-b", "feat/to-delete"]);
        fs::write(isolated.repo_path().join("branch_only.txt"), b"unmerged\n")
            .expect("write branch_only.txt");
        run_git(&["add", "branch_only.txt"]);
        run_git(&["commit", "-m", "feat: branch commit"]);
        let target_oid = run_git(&["rev-parse", "HEAD"]).trim().to_string();
        run_git(&["checkout", "main"]);

        // 经隔离 app_data_dir 的 dispatch_ipc_smoke 打开仓库
        let open_val = dispatch_ipc_smoke(
            "repo_open",
            json!({ "path": isolated.repo_path().to_string_lossy() }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("smoke repo_open must succeed");
        let repo_id = open_val["repoId"]
            .as_str()
            .expect("repoId string")
            .to_string();
        let state_ver = open_val["stateVersion"].as_u64().expect("stateVersion u64");

        // 1. 拒绝非本地引用命名空间与非法 expectedOid
        for bad_name in ["refs/tags/v1", "refs/remotes/origin/main"] {
            let err = dispatch_ipc_smoke(
                "repo_branch_delete",
                json!({
                    "request": {
                        "repoId": repo_id,
                        "name": bad_name,
                        "force": true,
                        "expectedOid": target_oid,
                        "operationId": "op-11p-bad-ns",
                        "expectedStateVersion": state_ver
                    }
                }),
                Some(app_data_dir.clone()),
            )
            .await
            .expect_err("non-local ref namespace must be rejected");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }

        let bad_oid_err = dispatch_ipc_smoke(
            "repo_branch_delete",
            json!({
                "request": {
                    "repoId": repo_id,
                    "name": "refs/heads/feat/to-delete",
                    "force": true,
                    "expectedOid": "deadbeef",
                    "operationId": "op-11p-bad-oid",
                    "expectedStateVersion": state_ver
                }
            }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect_err("short expectedOid must fail validation");
        assert_eq!(bad_oid_err.code, AppErrorCode::InvalidInput);

        // 2. 携带过期/不匹配的 40 位 expectedOid 返回 StaleState + branch_target_oid_changed + requiresReconfirmation=true
        let wrong_oid = if target_oid.starts_with('0') {
            "1111111111111111111111111111111111111111"
        } else {
            "0000000000000000000000000000000000000000"
        };
        let stale_err = dispatch_ipc_smoke(
            "repo_branch_delete",
            json!({
                "request": {
                    "repoId": repo_id,
                    "name": "refs/heads/feat/to-delete",
                    "force": true,
                    "expectedOid": wrong_oid,
                    "operationId": "op-11p-stale-oid",
                    "expectedStateVersion": state_ver
                }
            }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect_err("mismatched expectedOid must return StaleState");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        let stale_details = stale_err.details.as_ref().expect("stale details");
        assert_eq!(
            stale_details.get("reason").and_then(Value::as_str),
            Some("branch_target_oid_changed")
        );
        assert_eq!(
            stale_details
                .get("requiresReconfirmation")
                .and_then(Value::as_bool),
            Some(true)
        );

        // 目标 OID 不匹配的强删失败后无论成败都会重扫，状态版本可能推进；后续成功删除改用错误回执给出的最新版本
        let fresh_state_ver = stale_err.latest_state_version.unwrap_or(state_ver);

        // 3. 携带匹配 expectedOid 与完整 refs/heads/ 引用成功强删分支
        let del_val = dispatch_ipc_smoke(
            "repo_branch_delete",
            json!({
                "request": {
                    "repoId": repo_id,
                    "name": "refs/heads/feat/to-delete",
                    "force": true,
                    "expectedOid": target_oid,
                    "operationId": "op-11p-del-ok",
                    "expectedStateVersion": fresh_state_ver
                }
            }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect("matching expectedOid smoke delete must succeed");
        let parsed_resp: BranchOperationResponse =
            serde_json::from_value(del_val).expect("parse BranchOperationResponse");
        assert_eq!(
            parsed_resp.snapshot.state_version,
            parsed_resp.refs.state_version
        );
        assert!(!parsed_resp
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/to-delete"));

        let _ = dispatch_ipc_smoke(
            "repo_close",
            json!({ "repoId": repo_id }),
            Some(app_data_dir),
        )
        .await;
    });
}
