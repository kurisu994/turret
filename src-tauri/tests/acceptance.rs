//! 10P 跨平台边界、前后端共享契约金样、双向 IPC 冒烟与 M1.0 正式验收单一权威入口

#[path = "cases/a.rs"]
mod a;
#[path = "cases/b.rs"]
mod b;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Value};
use turret_lib::ipc::{
    ping, sanitize_diagnostic, AiGenerateCommitRequest, AppBootstrapResponse, AppError,
    AppErrorCode, CommitRequest, DiffRequest, DiffResponse, DiffThresholds, DiffTruncatedReason,
    HeadKind, IpcEventEnvelope, IpcStreamFrame, LayoutSnapshot, PingRequest, PingResponse,
    RepoOperationKind, RepoSnapshot, StagePathsRequest, UnstagePathsRequest, WindowKind,
    DEFAULT_MIDDLE_RATIO, DEFAULT_RIGHT_RATIO, DEFAULT_SIDEBAR_RATIO, MIN_MIDDLE_WIDTH,
    MIN_RIGHT_PANEL_WIDTH, MIN_SIDEBAR_WIDTH, MIN_WINDOW_WIDTH, SPLITTER_TOTAL_WIDTH,
};
use turret_lib::platform::{
    apply_platform_process_flags, build_git_command_spec, build_std_command,
    configure_command_with_adapter, current_platform, default_git_program, format_display_path,
    normalize_git_path, normalize_os_path, normalize_text, restore_text, AuthMode,
    CancellationPolicy, ExclusiveTempDir, GitRawPath, LineEnding, PathResolutionMode,
    PlatformTarget, RecordingCommandAdapter, CREATE_NO_WINDOW,
};
use turret_lib::thresholds::{
    count_line_chars, current_diff_thresholds, evaluate_chunk_limits, evaluate_diff_limits,
    DIFF_CHUNK_MAX_BYTES, DIFF_CHUNK_MAX_LINES, MAX_DIFF_BYTES, MAX_DIFF_LINES,
    MAX_DIFF_LINE_CHARS,
};
use turret_lib::{dispatch_ipc_smoke, execute_ipc_smoke_report, REGISTERED_IPC_COMMANDS};

const IPC_COMMANDS_FIXTURE: &str = include_str!("../../tests/fixtures/contracts/ipc-commands.json");
const IPC_GOLDEN_FIXTURE: &str = include_str!("../../tests/fixtures/contracts/ipc-golden.json");
const M11_GOLDEN_FIXTURE: &str = include_str!("../../tests/fixtures/contracts/m11-golden.json");
const THRESHOLDS_FIXTURE: &str = include_str!("../../tests/fixtures/contracts/thresholds.json");
const ACTIONS_EXPECTED_FIXTURE: &str =
    include_str!("../../tests/fixtures/contracts/actions-expected.json");
const CASES_A_SOURCE: &str = include_str!("cases/a.rs");
const CASES_A_STUB_SOURCE: &str = include_str!("cases_a.rs");
const CASES_B_SOURCE: &str = include_str!("cases/b.rs");

fn load_fixture(raw: &str) -> Value {
    serde_json::from_str(raw).expect("shared contract fixture must be valid JSON")
}

fn has_env(envs: &[(String, String)], key: &str, value: &str) -> bool {
    envs.iter().any(|(k, v)| k == key && v == value)
}

/// 递归采集真实仓库工作区与 `.git/**` 完整文件清单及原始字节（P1-09 零污染字节级比对）
fn capture_repo_files_and_git_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir)
            .expect("read repo directory")
            .map(|res| res.expect("read repo dir entry"))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let file_type = entry.file_type().expect("read entry file_type");
            if file_type.is_dir() {
                walk(base, &path, out);
            } else if file_type.is_file() {
                let rel = path
                    .strip_prefix(base)
                    .expect("strip repo root")
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = std::fs::read(&path).expect("read repo file bytes");
                out.insert(rel, bytes);
            }
        }
    }

    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

/// 从 Rust 源码提取所有 `#[test]` 标注的函数名（用于验收入口清单完整性与防零匹配/漏测/重复自检）
fn collect_rust_test_fn_names(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut pending_test = false;

    for raw_line in source.lines() {
        let code_line = raw_line.split("//").next().unwrap_or("").trim();
        if code_line.is_empty() {
            continue;
        }
        if code_line == "#[test]" || code_line.starts_with("#[test]") {
            pending_test = true;
            continue;
        }
        if pending_test {
            if code_line.starts_with("#[") {
                continue;
            }
            if let Some(rest) = code_line
                .strip_prefix("fn ")
                .or_else(|| code_line.strip_prefix("pub fn "))
                .or_else(|| code_line.strip_prefix("async fn "))
            {
                let fn_name = rest
                    .split(|ch: char| ch == '(' || ch == '<' || ch.is_whitespace())
                    .next()
                    .unwrap_or("")
                    .trim();
                if !fn_name.is_empty() {
                    names.push(fn_name.to_string());
                }
                pending_test = false;
            }
        }
    }

    names
}

#[test]
fn contract_acceptance_manifest_integrity() {
    // P0-08：校验 acceptance.rs 注册的 cases/a.rs 完整覆盖 a01–a16、3 项故障注入与 Q0/Q10，杜绝零匹配、漏测或重复 ID
    let test_fns = collect_rust_test_fn_names(CASES_A_SOURCE);
    assert!(
        !test_fns.is_empty(),
        "cases/a.rs must define executable #[test] functions"
    );

    let mut unique_names = BTreeSet::new();
    for name in &test_fns {
        assert!(
            unique_names.insert(name.clone()),
            "duplicate #[test] function name detected in cases/a.rs: {name}"
        );
    }

    let required_a_ids: Vec<String> = (1..=16).map(|n| format!("a{n:02}")).collect();
    for id in &required_a_ids {
        let prefix = format!("{id}_");
        let matched: Vec<&String> = test_fns
            .iter()
            .filter(|name| name.starts_with(&prefix))
            .collect();
        assert_eq!(
            matched.len(),
            1,
            "expected exactly 1 acceptance test for {id}, found {matched:?}"
        );
    }

    let discovered_a_ids: BTreeSet<String> = test_fns
        .iter()
        .filter_map(|name| {
            let bytes = name.as_bytes();
            if bytes.len() >= 4
                && bytes[0] == b'a'
                && bytes[1].is_ascii_digit()
                && bytes[2].is_ascii_digit()
                && bytes[3] == b'_'
            {
                Some(name[..3].to_string())
            } else {
                None
            }
        })
        .collect();
    let expected_a_id_set: BTreeSet<String> = required_a_ids.into_iter().collect();
    assert_eq!(
        discovered_a_ids, expected_a_id_set,
        "aXX test IDs in cases/a.rs must exactly match a01..=a16 without gaps or extra IDs"
    );

    let required_extra_prefixes = [
        "fault_injection_wrong_image_basis",
        "fault_injection_layout_cross_repo_leak",
        "fault_injection_menu_action_envelope",
        "q0_q10_pure_tool_audit",
        "regression_10i_config_hook_post_index_change_zero_trigger_during_ai_context",
        "regression_10i_dot_git_trailing_space_and_snapshot_drift_stale_state",
        "regression_10i_hook_output_secret_redaction_success_and_failure",
        "regression_10i_layout_multi_window_optimistic_concurrency_and_fixture_guard",
        "regression_10i_rename_single_path_unstage_fallback_and_stage_ancestor_conflict",
        "e2e_10i_main_workflow_integration_acceptance",
    ];
    for prefix in required_extra_prefixes {
        let matched: Vec<&String> = test_fns
            .iter()
            .filter(|name| name.starts_with(prefix))
            .collect();
        assert_eq!(
            matched.len(),
            1,
            "expected exactly 1 extra/regression/audit test for prefix '{prefix}', found {matched:?}"
        );
    }

    assert_eq!(
        test_fns.len(),
        16 + required_extra_prefixes.len(),
        "cases/a.rs test manifest must contain exactly {} tests (a01-a16 + 3 fault injections + Q0/Q10 + 10I regressions/e2e), found: {test_fns:?}",
        16 + required_extra_prefixes.len()
    );

    // 校验 src-tauri/tests/cases_a.rs 为纯说明性存根，不重复注册 mod 或 #[test]，保持 acceptance.rs 为单一权威入口
    for (idx, raw_line) in CASES_A_STUB_SOURCE.lines().enumerate() {
        let code_line = raw_line.split("//").next().unwrap_or("").trim();
        assert!(
            code_line.is_empty(),
            "src-tauri/tests/cases_a.rs must remain a comment-only stub to avoid duplicate compilation, found code at line {}: {code_line}",
            idx + 1
        );
    }
}

#[test]
fn contract_acceptance_b_manifest_integrity() {
    // C-R1-P1-11 / 11D.4：校验正式验收入口 acceptance.rs 注册的 cases/b.rs 完整覆盖 b01..=b09、并发多窗与全部 11C R2 回归用例，
    // 确保 `cargo test --locked --test acceptance b01` 等命令精确命中且零漂移
    let test_fns = collect_rust_test_fn_names(CASES_B_SOURCE);
    assert!(
        !test_fns.is_empty(),
        "cases/b.rs must define executable #[test] functions"
    );

    let mut unique_names = BTreeSet::new();
    for name in &test_fns {
        assert!(
            unique_names.insert(name.clone()),
            "duplicate #[test] function name detected in cases/b.rs: {name}"
        );
    }

    let required_b_ids: Vec<String> = (1..=9).map(|n| format!("b{n:02}")).collect();
    for id in &required_b_ids {
        let prefix = format!("{id}_");
        let matched: Vec<&String> = test_fns
            .iter()
            .filter(|name| name.starts_with(&prefix))
            .collect();
        assert_eq!(
            matched.len(),
            1,
            "expected exactly 1 acceptance test for {id} in cases/b.rs, found {matched:?}"
        );
    }

    let discovered_b_ids: BTreeSet<String> = test_fns
        .iter()
        .filter_map(|name| {
            let bytes = name.as_bytes();
            if bytes.len() >= 4
                && bytes[0] == b'b'
                && bytes[1].is_ascii_digit()
                && bytes[2].is_ascii_digit()
                && bytes[3] == b'_'
            {
                Some(name[..3].to_string())
            } else {
                None
            }
        })
        .collect();
    let expected_b_id_set: BTreeSet<String> = required_b_ids.into_iter().collect();
    assert_eq!(
        discovered_b_ids, expected_b_id_set,
        "bXX test IDs in cases/b.rs must exactly match b01..=b09 without gaps or extras"
    );

    let required_extra_names = [
        "concurrent_multi_window_no_stream_cross_talk",
        "regression_11c_r2_p0_01_ignore_file_overwrite_guard",
        "regression_11c_r2_p0_02_force_delete_expected_oid_and_worktree_guard",
        "regression_11c_r2_p0_03_dual_writable_remotes_push_remote_priority",
        "regression_11c_r2_p1_01_heterogeneous_upstream_pull_no_args",
        "regression_11c_r2_p1_02_ambiguous_same_name_branch_and_tag",
        "regression_11c_r2_p1_03_merge_respects_repo_merge_ff_config",
        "regression_11c_r2_p1_04_post_checkout_hook_failure_and_refresh_recovery_block",
        "regression_11c_r2_p1_06_p1_08_native_menu_branch_actions_and_cross_repo_pre_cancel_isolation",
        "regression_11c_r2_p1_15_fetch_success_with_existing_merge_conflict",
        "regression_11c_r2_p2_01_p1_10_trace2_non_hook_pre_push_counterexample_and_env_isolation",
    ];
    for expected_name in required_extra_names {
        let matched: Vec<&String> = test_fns
            .iter()
            .filter(|name| name.as_str() == expected_name)
            .collect();
        assert_eq!(
            matched.len(),
            1,
            "expected exactly 1 acceptance b-track test '{expected_name}', found {matched:?}"
        );
    }

    let expected_total = 9 + required_extra_names.len();
    assert_eq!(
        test_fns.len(),
        expected_total,
        "cases/b.rs test manifest in acceptance.rs must contain exactly {expected_total} tests, found: {test_fns:?}"
    );

    for forbidden in [
        "tokio::select!",
        "tokio::join!",
        "tokio::try_join!",
        "#[tokio::test]",
        "target_os",
    ] {
        assert!(
            !CASES_B_SOURCE.contains(forbidden),
            "cases/b.rs must not contain forbidden token '{forbidden}'"
        );
    }
}

#[test]
fn contract_platform_line_endings_lf_crlf_and_mixed_roundtrip() {
    let cases = [
        ("", LineEnding::Lf, false),
        ("single line", LineEnding::Lf, false),
        ("alpha\nbeta", LineEnding::Lf, false),
        ("alpha\nbeta\n", LineEnding::Lf, true),
        ("alpha\r\nbeta", LineEnding::Crlf, false),
        ("alpha\r\nbeta\r\n", LineEnding::Crlf, true),
        ("\n", LineEnding::Lf, true),
        ("\r\n", LineEnding::Crlf, true),
        ("a\r\nb\nc", LineEnding::Mixed, false),
        ("a\nb\r\nc\r\n", LineEnding::Mixed, true),
    ];

    for (raw, expected_ending, expected_trailing) in cases {
        let norm = normalize_text(raw);
        assert_eq!(norm.line_ending, expected_ending);
        assert_eq!(norm.has_trailing_newline, expected_trailing);
        assert!(!norm.content.contains("\r\n"));
        assert_eq!(restore_text(&norm), raw);
    }
}

#[test]
fn contract_platform_paths_chinese_and_spaces() {
    let raw_win = "工作区\\功能 模块\\提交 说明.md";
    let win = normalize_git_path(raw_win, PlatformTarget::Windows);
    assert_eq!(win.git_path, "工作区/功能 模块/提交 说明.md");
    assert_eq!(win.display_path, "工作区\\功能 模块\\提交 说明.md");
    assert_eq!(win.target, PlatformTarget::Windows);

    let raw_posix = "工作区/功能 模块/提交 说明.md";
    for target in [PlatformTarget::MacOs, PlatformTarget::Linux] {
        let norm = normalize_git_path(raw_posix, target);
        assert_eq!(norm.git_path, "工作区/功能 模块/提交 说明.md");
        assert_eq!(norm.display_path, "工作区/功能 模块/提交 说明.md");
        assert_eq!(norm.target, target);
    }
}

#[test]
fn contract_platform_paths_windows_drive_extended_root_unc_and_git_raw_path() {
    let drive_file = normalize_os_path(
        "C:\\Users\\Dev\\My Repo//src\\main.rs\\",
        PlatformTarget::Windows,
    );
    assert_eq!(drive_file.git_path, "C:/Users/Dev/My Repo/src/main.rs");
    assert_eq!(
        drive_file.display_path,
        "C:\\Users\\Dev\\My Repo\\src\\main.rs"
    );

    let drive_root = normalize_os_path("D:\\", PlatformTarget::Windows);
    assert_eq!(drive_root.git_path, "D:/");
    assert_eq!(drive_root.display_path, "D:\\");

    let ext_drive_root = normalize_os_path("\\\\?\\C:\\", PlatformTarget::Windows);
    assert_eq!(ext_drive_root.git_path, "//?/C:/");
    assert_eq!(ext_drive_root.display_path, "\\\\?\\C:\\");

    let ext_drive_sub = normalize_os_path("\\\\?\\C:\\work\\repo\\", PlatformTarget::Windows);
    assert_eq!(ext_drive_sub.git_path, "//?/C:/work/repo");
    assert_eq!(ext_drive_sub.display_path, "\\\\?\\C:\\work\\repo");

    let unc_root = normalize_os_path("\\\\fileserver\\share\\", PlatformTarget::Windows);
    assert_eq!(unc_root.git_path, "//fileserver/share/");
    assert_eq!(unc_root.display_path, "\\\\fileserver\\share\\");

    let unc = normalize_os_path(
        "\\\\fileserver\\share//team\\docs/spec.md",
        PlatformTarget::Windows,
    );
    assert_eq!(unc.git_path, "//fileserver/share/team/docs/spec.md");
    assert_eq!(
        unc.display_path,
        "\\\\fileserver\\share\\team\\docs\\spec.md"
    );
    assert_eq!(
        format_display_path("src/ui/App.svelte", PlatformTarget::Windows),
        "src\\ui\\App.svelte"
    );

    // Git 原始路径标识严禁将字面 a\b 替换合并为 a/b
    let raw_backslash = GitRawPath::from_git_str("a\\b");
    let raw_slash = GitRawPath::from_git_str("a/b");
    assert_ne!(raw_backslash, raw_slash);
    assert_ne!(raw_backslash.raw_bytes_hex, raw_slash.raw_bytes_hex);
    assert_eq!(raw_backslash.to_bytes().unwrap(), b"a\\b");
    assert_eq!(raw_slash.to_bytes().unwrap(), b"a/b");
}

#[test]
fn contract_platform_paths_posix_literal_backslash_preserved() {
    let raw = "docs//中文 路径/file\\with\\backslash.txt/";
    for target in [PlatformTarget::MacOs, PlatformTarget::Linux] {
        let norm = normalize_os_path(raw, target);
        assert_eq!(norm.git_path, "docs/中文 路径/file\\with\\backslash.txt");
        assert_eq!(
            norm.display_path,
            "docs/中文 路径/file\\with\\backslash.txt"
        );
        assert_eq!(
            format_display_path(&norm.git_path, target),
            "docs/中文 路径/file\\with\\backslash.txt"
        );
    }

    let root = normalize_os_path("///", PlatformTarget::MacOs);
    assert_eq!(root.git_path, "/");
    assert_eq!(root.display_path, "/");
}

#[test]
fn contract_platform_process_policy_dual_targets_and_adapters() {
    assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    assert_eq!(default_git_program(PlatformTarget::Windows), "git.exe");
    assert_eq!(default_git_program(PlatformTarget::MacOs), "git");
    assert_eq!(default_git_program(PlatformTarget::Linux), "git");

    let win_bg = build_git_command_spec(
        PlatformTarget::Windows,
        None,
        &["status", "--porcelain=v2"],
        Some("C:\\repo"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    assert_eq!(win_bg.program, "git.exe");
    assert_eq!(win_bg.policy.creation_flags, Some(CREATE_NO_WINDOW));
    assert_eq!(win_bg.policy.cancellation, CancellationPolicy::ProcessTree);
    assert!(win_bg.policy.suppress_terminal_prompt);
    assert!(has_env(
        &win_bg.policy.env_overrides,
        "GIT_TERMINAL_PROMPT",
        "0"
    ));

    let mac_fg = build_git_command_spec(
        PlatformTarget::MacOs,
        Some("/opt/homebrew/bin/git"),
        &["pull"],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    assert_eq!(mac_fg.program, "/opt/homebrew/bin/git");
    assert_eq!(mac_fg.policy.creation_flags, None);
    assert!(!mac_fg.policy.suppress_terminal_prompt);
    assert!(mac_fg.policy.env_overrides.is_empty());

    let host_spec = build_git_command_spec(
        current_platform(),
        None,
        &["--version"],
        Some("/tmp/repo"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );

    let recorded: RecordingCommandAdapter = configure_command_with_adapter::<
        turret_lib::platform::os_adapter::CurrentOsAdapter,
        RecordingCommandAdapter,
    >(&host_spec);
    assert_eq!(recorded.program, host_spec.program);
    assert_eq!(recorded.args, vec!["--version"]);
    assert_eq!(recorded.cwd.as_deref(), Some("/tmp/repo"));
    assert_eq!(recorded.apply_count, 1);
    assert_eq!(recorded.creation_flags, host_spec.policy.creation_flags);
    assert!(has_env(&recorded.env, "GIT_TERMINAL_PROMPT", "0"));

    let mut std_cmd = build_std_command(&host_spec);
    apply_platform_process_flags(&mut std_cmd, &host_spec.policy);
    let applied_prompt = std_cmd.get_envs().any(|(key, val)| {
        key == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && val == Some(std::ffi::OsStr::new("0"))
    });
    assert!(applied_prompt);
}

#[test]
fn contract_ipc_command_registry_and_action_events_match_shared_fixtures() {
    let commands_doc = load_fixture(IPC_COMMANDS_FIXTURE);
    let fixture_names: BTreeSet<String> = commands_doc["commands"]
        .as_array()
        .expect("commands array")
        .iter()
        .map(|entry| {
            entry["name"]
                .as_str()
                .expect("command name string")
                .to_string()
        })
        .collect();
    let rust_names: BTreeSet<String> = REGISTERED_IPC_COMMANDS
        .iter()
        .map(|s| (*s).to_string())
        .collect();

    assert_eq!(fixture_names.len(), 40);
    assert_eq!(
        rust_names, fixture_names,
        "Rust REGISTERED_IPC_COMMANDS and shared fixture ipc-commands.json must have empty bidirectional diff"
    );

    let actions_doc = load_fixture(ACTIONS_EXPECTED_FIXTURE);
    let actions = actions_doc["actions"].as_array().expect("actions array");
    assert_eq!(
        actions.len(),
        actions_doc["expectedCount"].as_u64().unwrap() as usize
    );
    for action in actions {
        let event_id = action["eventId"].as_str().expect("eventId string");
        assert!(
            !event_id.contains('.'),
            "Tauri 2.13.1 forbids '.' in event name: {event_id}"
        );
        assert!(
            event_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '/' | ':' | '_')),
            "Illegal Tauri event char in {event_id}"
        );
    }
}

#[test]
fn contract_ipc_shared_golden_json_roundtrips() {
    let golden = load_fixture(IPC_GOLDEN_FIXTURE);

    // 1. Default layout
    let golden_layout: LayoutSnapshot =
        serde_json::from_value(golden["defaultLayout"].clone()).expect("defaultLayout");
    assert_eq!(golden_layout.window_kind, WindowKind::Main);
    assert_eq!(golden_layout, LayoutSnapshot::default_main());
    assert_eq!(golden_layout.sidebar_ratio, DEFAULT_SIDEBAR_RATIO);
    assert_eq!(golden_layout.middle_ratio, DEFAULT_MIDDLE_RATIO);
    assert_eq!(golden_layout.right_ratio, DEFAULT_RIGHT_RATIO);
    assert_eq!(
        golden_layout.sidebar_ratio + golden_layout.middle_ratio + golden_layout.right_ratio,
        1.0
    );

    // 2. Ping & Bootstrap
    let ping_req: PingRequest =
        serde_json::from_value(golden["pingRequest"].clone()).expect("pingRequest");
    let ping_golden_res: PingResponse =
        serde_json::from_value(golden["pingResponse"].clone()).expect("pingResponse");
    assert_eq!(ping_req.nonce, ping_golden_res.nonce);
    assert_eq!(ping_golden_res.pong, "pong");

    let live_ping = ping(ping_req).expect("ping command should succeed");
    assert_eq!(live_ping.pong, "pong");
    assert_eq!(live_ping.nonce, ping_golden_res.nonce);
    assert_eq!(live_ping.platform, current_platform());

    let bootstrap_golden: AppBootstrapResponse =
        serde_json::from_value(golden["bootstrap"].clone()).expect("bootstrap");
    assert_eq!(
        bootstrap_golden.default_layout,
        LayoutSnapshot::default_main()
    );
    assert_eq!(bootstrap_golden.diff_thresholds, current_diff_thresholds());
    assert_eq!(bootstrap_golden.isolated_mode, Some(false));
    assert_eq!(
        serde_json::to_value(&bootstrap_golden).unwrap(),
        golden["bootstrap"]
    );

    // 向后兼容：省略 isolatedMode 的旧 bootstrap 载荷应反序列化为 None；显式 null、字符串、数字与对象均须拒绝
    let mut legacy_bootstrap = golden["bootstrap"].clone();
    legacy_bootstrap
        .as_object_mut()
        .expect("引导金样应为 JSON 对象")
        .remove("isolatedMode");
    let decoded_legacy_bootstrap: AppBootstrapResponse =
        serde_json::from_value(legacy_bootstrap.clone())
            .expect("缺省 isolatedMode 的旧版引导金样必须向后兼容反序列化");
    assert_eq!(decoded_legacy_bootstrap.isolated_mode, None);
    assert_eq!(
        serde_json::to_value(&decoded_legacy_bootstrap).expect("重序列化旧版引导对象必须成功"),
        legacy_bootstrap
    );
    for bad_isolated_value in [json!(null), json!("true"), json!(1), json!({})] {
        let mut bad_bootstrap = legacy_bootstrap.clone();
        bad_bootstrap
            .as_object_mut()
            .expect("引导金样应为 JSON 对象")
            .insert("isolatedMode".to_string(), bad_isolated_value.clone());
        assert!(
            serde_json::from_value::<AppBootstrapResponse>(bad_bootstrap).is_err(),
            "非布尔或显式 null 的 bootstrap.isolatedMode 必须反序列化失败，样本: {bad_isolated_value:?}"
        );
    }

    // 3. RepoSnapshot (with independent indexStatus/worktreeStatus & separated hasStagedChanges/canCommit)
    let snapshot: RepoSnapshot =
        serde_json::from_value(golden["repoSnapshot"].clone()).expect("repoSnapshot");
    assert_eq!(
        serde_json::to_value(&snapshot).unwrap(),
        golden["repoSnapshot"]
    );
    assert!(snapshot.allowed_actions.has_staged_changes);
    assert!(!snapshot.allowed_actions.can_commit);
    assert_eq!(snapshot.files.len(), 2);

    for (kind, wire) in [
        (HeadKind::Unborn, "Unborn"),
        (HeadKind::Detached, "Detached"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(wire));
    }
    for (op, wire) in [
        (RepoOperationKind::None, "None"),
        (RepoOperationKind::Merging, "Merging"),
        (RepoOperationKind::CherryPicking, "CherryPicking"),
        (RepoOperationKind::Reverting, "Reverting"),
    ] {
        assert_eq!(serde_json::to_value(op).unwrap(), json!(wire));
    }

    // 4. DiffRequest, summary DiffResponse, text DiffResponse & image DiffResponse
    let diff_req: DiffRequest =
        serde_json::from_value(golden["diffRequest"].clone()).expect("diffRequest");
    assert_eq!(
        serde_json::to_value(&diff_req).unwrap(),
        golden["diffRequest"]
    );

    let diff_res: DiffResponse =
        serde_json::from_value(golden["diffResponse"].clone()).expect("diffResponse");
    assert_eq!(
        serde_json::to_value(&diff_res).unwrap(),
        golden["diffResponse"]
    );
    assert!(diff_res.summary_only);
    assert!(diff_res.lines.is_empty());
    assert_eq!(diff_res.total_chunks, 7);
    assert_eq!(diff_res.chunks.len(), 1);
    assert_eq!(diff_res.chunks[0].total_chunks, 7);

    let text_diff_res: DiffResponse =
        serde_json::from_value(golden["textDiffResponse"].clone()).expect("textDiffResponse");
    assert_eq!(
        serde_json::to_value(&text_diff_res).unwrap(),
        golden["textDiffResponse"]
    );
    assert!(!text_diff_res.summary_only);
    assert!(text_diff_res.truncated_reasons.is_empty());
    assert_eq!(text_diff_res.total_chunks, 1);
    assert_eq!(text_diff_res.lines.len(), 3);

    let img_res: DiffResponse =
        serde_json::from_value(golden["imageDiffResponse"].clone()).expect("imageDiffResponse");
    assert_eq!(
        serde_json::to_value(&img_res).unwrap(),
        golden["imageDiffResponse"]
    );
    let img_meta = img_res.image_diff.expect("imageDiff metadata");
    assert!(img_meta.old_side.is_some() && img_meta.new_side.is_some());

    // 5. Write Requests & AiGenerateCommitRequest
    let stage_req: StagePathsRequest =
        serde_json::from_value(golden["writeRequests"]["stagePaths"].clone()).expect("stagePaths");
    assert_eq!(
        serde_json::to_value(&stage_req).unwrap(),
        golden["writeRequests"]["stagePaths"]
    );
    let unstage_req: UnstagePathsRequest =
        serde_json::from_value(golden["writeRequests"]["unstagePaths"].clone())
            .expect("unstagePaths");
    assert_eq!(
        serde_json::to_value(&unstage_req).unwrap(),
        golden["writeRequests"]["unstagePaths"]
    );
    let commit_req: CommitRequest =
        serde_json::from_value(golden["writeRequests"]["commit"].clone()).expect("commit");
    assert_eq!(
        serde_json::to_value(&commit_req).unwrap(),
        golden["writeRequests"]["commit"]
    );

    let ai_req: AiGenerateCommitRequest =
        serde_json::from_value(golden["aiGenerateCommitRequest"].clone())
            .expect("aiGenerateCommitRequest");
    assert_eq!(
        serde_json::to_value(&ai_req).unwrap(),
        golden["aiGenerateCommitRequest"]
    );

    // 6. All AppError variants
    let error_values = golden["appErrors"].as_array().expect("appErrors array");
    assert_eq!(error_values.len(), 12);
    for err_val in error_values {
        let decoded: AppError =
            serde_json::from_value(err_val.clone()).expect("AppError golden decode");
        assert_eq!(&serde_json::to_value(&decoded).unwrap(), err_val);
    }

    // 7. Stream frames (unified requestId + operationId) & EventEnvelope
    for frame_val in golden["streamFrames"].as_array().expect("streamFrames") {
        let frame: IpcStreamFrame =
            serde_json::from_value(frame_val.clone()).expect("IpcStreamFrame decode");
        assert_eq!(&serde_json::to_value(&frame).unwrap(), frame_val);
    }

    let env: IpcEventEnvelope =
        serde_json::from_value(golden["eventEnvelope"].clone()).expect("eventEnvelope");
    assert_eq!(serde_json::to_value(&env).unwrap(), golden["eventEnvelope"]);
}

#[test]
fn contract_m11_golden_and_commands_match_shared_fixtures() {
    use serde::{Deserialize, Serialize};
    use turret_lib::ipc::{
        validate_checkout_ref_request, validate_clone_request, validate_clone_stream_frame,
        validate_commit_diff_request, validate_fetch_request, validate_history_request,
        validate_pull_request, validate_push_request, validate_repo_identity_update_request,
        validate_sync_stream_frame, AmendBaselineRequest, AmendBaselineResponse,
        BookmarkMutationRequest, BookmarkStoreSnapshot, BranchCreateRequest, BranchDeleteRequest,
        BranchOperationResponse, BranchRenameRequest, CheckoutRefRequest, CloneCancelRequest,
        CloneCancelResponse, CloneCleanupStatus, CloneRepoRequest, CloneRepoResponse,
        CloneStreamFrame, CommitDetailRequest, CommitDetailResponse, CommitHistoryPage,
        CommitHistoryRequest, DiffBasis, DiffLineKind, FetchRequest, InitRepoRequest,
        InitRepoResponse, ListRefsRequest, MergeBranchRequest, OpenInEditorRequest,
        OpenInEditorResult, PullRequest, PushRequest, RebaseBranchRequest, RefSelectionIntent,
        RefTreeSnapshot, RepoIdentityField, RepoIdentityGitConfigKey, RepoIdentityPatchOp,
        RepoIdentityRequest, RepoIdentitySnapshot, RepoIdentityUpdateRequest,
        RepoIdentityUpdateResponse, SyncAuthMode, SyncOperationResponse, SyncStreamFrame,
        WindowFocusRequest, WindowFocusResponse,
    };

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct M11GoldenContractFixture {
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

    // 1. 校验 m11-golden.json 全量 41 个顶层键反序列化（含 commitDiffRequests/Responses 与 openInEditorRequests/Results）
    let raw_value = load_fixture(M11_GOLDEN_FIXTURE);
    let raw_obj = raw_value
        .as_object()
        .expect("m11-golden.json root must be a JSON object");
    assert_eq!(
        raw_obj.len(),
        41,
        "m11-golden.json must contain strictly 41 top-level keys"
    );

    let parsed: M11GoldenContractFixture =
        serde_json::from_value(raw_value.clone()).expect("deserialize full m11-golden.json");
    assert_eq!(parsed.version, "v11P-1");

    // 2. 除 commitDiffRequests / commitDiffResponses 外，其余 39 个顶层键执行原始 JSON Value 无损往返校验
    let reserialized_value =
        serde_json::to_value(&parsed).expect("re-serialize M11GoldenContractFixture");
    let reserialized_obj = reserialized_value
        .as_object()
        .expect("re-serialized M11GoldenContractFixture must be a JSON object");
    assert_eq!(reserialized_obj.len(), 41);
    for (key, orig_val) in raw_obj {
        if key == "commitDiffRequests" || key == "commitDiffResponses" {
            continue;
        }
        assert_eq!(
            reserialized_obj.get(key),
            Some(orig_val),
            "M1.1 golden key '{key}' must roundtrip losslessly"
        );
    }

    // 3. 对 commitDiffRequests 与 commitDiffResponses 执行强类型往返校验与显式 commit_oid / parent_oid 断言
    // （parent_oid 携带 skip_serializing_if = "Option::is_none"，"parentOid": null 反序列化为 None 且重序列化时省略该键）
    assert_eq!(parsed.commit_diff_requests.len(), 3);
    assert_eq!(parsed.commit_diff_responses.len(), 3);

    let commit_diff_reqs_value =
        serde_json::to_value(&parsed.commit_diff_requests).expect("serialize commitDiffRequests");
    let reparsed_reqs: Vec<DiffRequest> = serde_json::from_value(commit_diff_reqs_value.clone())
        .expect("re-deserialize commitDiffRequests");
    assert_eq!(reparsed_reqs, parsed.commit_diff_requests);

    let commit_diff_resps_value =
        serde_json::to_value(&parsed.commit_diff_responses).expect("serialize commitDiffResponses");
    let reparsed_resps: Vec<DiffResponse> = serde_json::from_value(commit_diff_resps_value.clone())
        .expect("re-deserialize commitDiffResponses");
    assert_eq!(reparsed_resps, parsed.commit_diff_responses);

    // 显式核对 Parent 1、Parent 2 切换与根提交 parent_oid == None 空树语义
    assert_eq!(parsed.commit_diff_requests[0].basis, DiffBasis::Commit);
    assert_eq!(
        parsed.commit_diff_requests[0].commit_oid.as_deref(),
        Some("cccccccccccccccccccccccccccccccccccccccc")
    );
    assert_eq!(
        parsed.commit_diff_requests[0].parent_oid.as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    assert_eq!(
        parsed.commit_diff_requests[1].commit_oid,
        parsed.commit_diff_requests[0].commit_oid
    );
    assert_eq!(
        parsed.commit_diff_requests[1].repo_path,
        parsed.commit_diff_requests[0].repo_path
    );
    assert_eq!(
        parsed.commit_diff_requests[1].parent_oid.as_deref(),
        Some("dddddddddddddddddddddddddddddddddddddddd")
    );
    assert_ne!(
        parsed.commit_diff_requests[0].parent_oid,
        parsed.commit_diff_requests[1].parent_oid
    );
    assert_eq!(
        parsed.commit_diff_requests[2].commit_oid.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(parsed.commit_diff_requests[2].parent_oid, None);
    assert!(
        commit_diff_reqs_value[2]
            .as_object()
            .and_then(|obj| obj.get("parentOid"))
            .is_none(),
        "root commit DiffRequest with parent_oid=None must omit parentOid on re-serialization"
    );

    assert_eq!(
        parsed.commit_diff_responses[0].commit_oid.as_deref(),
        Some("cccccccccccccccccccccccccccccccccccccccc")
    );
    assert_eq!(
        parsed.commit_diff_responses[0].parent_oid.as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    assert_eq!(
        parsed.commit_diff_responses[1].commit_oid.as_deref(),
        Some("cccccccccccccccccccccccccccccccccccccccc")
    );
    assert_eq!(
        parsed.commit_diff_responses[1].parent_oid.as_deref(),
        Some("dddddddddddddddddddddddddddddddddddddddd")
    );
    assert_ne!(
        parsed.commit_diff_responses[0].source_fingerprint,
        parsed.commit_diff_responses[1].source_fingerprint
    );
    assert_eq!(
        parsed.commit_diff_responses[2].commit_oid.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(parsed.commit_diff_responses[2].parent_oid, None);
    assert_eq!(parsed.commit_diff_responses[2].old_mode, None);
    assert!(parsed.commit_diff_responses[2]
        .lines
        .iter()
        .all(|line| line.kind == DiffLineKind::Addition));
    assert!(
        commit_diff_resps_value[2]
            .as_object()
            .and_then(|obj| obj.get("parentOid"))
            .is_none(),
        "root commit DiffResponse with parent_oid=None must omit parentOid on re-serialization"
    );

    for req in &parsed.commit_diff_requests {
        validate_commit_diff_request(req)
            .expect("all golden commitDiffRequests must pass validate_commit_diff_request");
    }

    // 校验共享金样中的 openInEditorRequests / openInEditorResults（含首尾空白、gitraw:、gitraw:lit: 与 POSIX 反斜杠样本）
    assert_eq!(parsed.open_in_editor_requests.len(), 4);
    assert_eq!(parsed.open_in_editor_results.len(), 4);
    for (req, res) in parsed
        .open_in_editor_requests
        .iter()
        .zip(parsed.open_in_editor_results.iter())
    {
        turret_lib::commands::validate_open_in_editor_request_path(&req.path).unwrap_or_else(
            |err| {
                panic!(
                    "golden openInEditorRequest '{}' must validate: {err}",
                    req.path
                )
            },
        );
        assert_eq!(req.repo_id, res.repo_id);
        assert_eq!(req.path, res.path);
    }
    assert_eq!(
        parsed.open_in_editor_requests[0].path,
        " src/冲突 文件 .ts "
    );
    assert_eq!(parsed.open_in_editor_requests[1].path, "gitraw:20");
    assert_eq!(
        parsed.open_in_editor_requests[2].path,
        "gitraw:lit:gitraw:conflict.txt"
    );
    assert_eq!(
        parsed.open_in_editor_requests[3].path,
        r"docs/file\\name.txt"
    );
    assert!(parsed.open_in_editor_results[0].opened);
    assert!(!parsed.open_in_editor_results[3].opened);

    // 4. 校验关键 M1.1 跨消息不变量、严格白名单与生产校验器全通过
    validate_repo_identity_update_request(&parsed.repo_identity_update_request)
        .expect("golden repoIdentityUpdateRequest must validate");
    validate_clone_request(&parsed.clone_request).expect("golden cloneRequest must validate");
    validate_history_request(&parsed.commit_history_request)
        .expect("golden commitHistoryRequest must validate");
    validate_fetch_request(&parsed.fetch_request).expect("golden fetchRequest must validate");
    validate_pull_request(&parsed.pull_request).expect("golden pullRequest must validate");
    validate_push_request(&parsed.push_request).expect("golden pushRequest must validate");
    validate_checkout_ref_request(&parsed.checkout_ref_request)
        .expect("golden checkoutRefRequest must validate");

    for frame in &parsed.clone_frames {
        validate_clone_stream_frame(frame).expect("golden clone frame must validate");
    }
    for frame in &parsed.sync_frames {
        validate_sync_stream_frame(frame).expect("golden sync frame must validate");
    }

    assert_eq!(
        parsed.checkout_ref_request.intent,
        RefSelectionIntent::Checkout
    );
    assert!(parsed.push_request.publish);
    assert_eq!(
        parsed.push_request.auth_mode,
        SyncAuthMode::ForegroundInteractive
    );

    // 核对 Clone 取消终帧与 cloneCancelResponse 跨消息一致
    let cancelled_frame = parsed
        .clone_frames
        .iter()
        .find_map(|frame| match frame {
            CloneStreamFrame::Cancelled {
                operation_id,
                cleanup_status,
                retained_temp_path,
                ..
            } if operation_id == &parsed.clone_cancel_response.operation_id => {
                Some((*cleanup_status, retained_temp_path.as_deref()))
            }
            _ => None,
        })
        .expect("golden cloneFrames must include matching Cancelled terminal frame");
    assert_eq!(cancelled_frame.0, CloneCleanupStatus::RetainedUncertain);
    assert_eq!(
        cancelled_frame.0,
        parsed.clone_cancel_response.cleanup_status
    );
    assert_eq!(
        cancelled_frame.1,
        parsed.clone_cancel_response.retained_temp_path.as_deref()
    );
    assert_eq!(
        parsed.clone_cancel_response.retained_temp_path.as_deref(),
        Some("/tmp/turret-clone-uncertain")
    );

    // 核对 RepoIdentityFieldWriteResult 严格枚举白名单
    assert_eq!(parsed.repo_identity_update_response.results.len(), 3);
    assert_eq!(
        parsed.repo_identity_update_response.results[0].field,
        RepoIdentityField::UserName
    );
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

    // 5. 校验共享 ipc-commands.json（40 命令，含全部 M1.1 命令、repo_open_in_editor 与 M1.2 Wave 2A 命令）与 REGISTERED_IPC_COMMANDS 严格一致
    let commands_doc = load_fixture(IPC_COMMANDS_FIXTURE);
    let commands_arr = commands_doc["commands"]
        .as_array()
        .expect("ipc-commands.json commands array");
    assert_eq!(commands_arr.len(), 40);
    assert_eq!(REGISTERED_IPC_COMMANDS.len(), 40);

    let fixture_names: BTreeSet<&str> = commands_arr
        .iter()
        .map(|entry| entry["name"].as_str().expect("command name string"))
        .collect();
    let rust_names: BTreeSet<&str> = REGISTERED_IPC_COMMANDS.iter().copied().collect();
    assert_eq!(fixture_names, rust_names);

    for stream_cmd in ["repo_clone", "repo_fetch", "repo_pull", "repo_push"] {
        let entry = commands_arr
            .iter()
            .find(|item| item["name"].as_str() == Some(stream_cmd))
            .unwrap_or_else(|| panic!("missing M1.1 streaming command '{stream_cmd}'"));
        assert_eq!(
            entry["argKeys"],
            json!(["request", "onEvent"]),
            "M1.1 streaming command '{stream_cmd}' must require [request, onEvent]"
        );
    }
}

#[test]
fn contract_thresholds_shared_fixture_and_boundary_samples() {
    let fixture = load_fixture(THRESHOLDS_FIXTURE);
    let fixture_thresholds: DiffThresholds =
        serde_json::from_value(fixture["diffThresholds"].clone()).expect("diffThresholds");
    assert_eq!(fixture_thresholds, current_diff_thresholds());
    assert_eq!(fixture_thresholds.max_diff_lines, MAX_DIFF_LINES);
    assert_eq!(fixture_thresholds.max_diff_bytes, MAX_DIFF_BYTES);
    assert_eq!(fixture_thresholds.max_diff_line_chars, MAX_DIFF_LINE_CHARS);
    assert_eq!(
        fixture_thresholds.diff_chunk_max_lines,
        DIFF_CHUNK_MAX_LINES
    );
    assert_eq!(
        fixture_thresholds.diff_chunk_max_bytes,
        DIFF_CHUNK_MAX_BYTES
    );

    let example_text = fixture["charCountSemantics"]["exampleText"]
        .as_str()
        .expect("exampleText");
    let expected_scalars = fixture["charCountSemantics"]["exampleScalarCount"]
        .as_u64()
        .expect("exampleScalarCount") as usize;
    assert_eq!(count_line_chars(example_text), expected_scalars);

    for group_key in ["lines", "bytes", "lineChars"] {
        let samples = fixture["boundarySamples"]["diffLimits"][group_key]
            .as_array()
            .expect("diffLimits sample array");
        assert_eq!(samples.len(), 3);
        for sample in samples {
            let eval = evaluate_diff_limits(
                sample["lines"].as_u64().unwrap() as usize,
                sample["bytes"].as_u64().unwrap() as usize,
                sample["maxLineChars"].as_u64().unwrap() as usize,
            );
            assert_eq!(eval.summary_only, sample["summaryOnly"].as_bool().unwrap());
            let expected_reasons: Vec<DiffTruncatedReason> =
                serde_json::from_value(sample["reasons"].clone()).unwrap();
            assert_eq!(eval.reasons, expected_reasons);
        }
    }

    for group_key in ["lines", "bytes"] {
        let samples = fixture["boundarySamples"]["chunkLimits"][group_key]
            .as_array()
            .expect("chunkLimits sample array");
        assert_eq!(samples.len(), 3);
        for sample in samples {
            let exceeds = evaluate_chunk_limits(
                sample["lines"].as_u64().unwrap() as usize,
                sample["bytes"].as_u64().unwrap() as usize,
            );
            assert_eq!(exceeds, sample["exceedsChunkLimit"].as_bool().unwrap());
        }
    }
}

#[test]
fn contract_layout_column_ratios_and_900px_no_clipping() {
    assert_eq!(MIN_WINDOW_WIDTH, 900);
    const {
        assert!(
            MIN_SIDEBAR_WIDTH + MIN_MIDDLE_WIDTH + MIN_RIGHT_PANEL_WIDTH + SPLITTER_TOTAL_WIDTH
                <= 880
        );
    }

    let default_layout = LayoutSnapshot::default_main();
    assert!(default_layout.has_valid_column_ratios());
    assert_eq!(default_layout.sidebar_ratio, 0.1875);
    assert_eq!(default_layout.middle_ratio, 0.4375);
    assert_eq!(default_layout.right_ratio, 0.375);

    let cols_900 = default_layout.resolve_column_widths(MIN_WINDOW_WIDTH);
    assert!(cols_900.sidebar_width >= MIN_SIDEBAR_WIDTH);
    assert!(cols_900.middle_width >= MIN_MIDDLE_WIDTH);
    assert!(cols_900.right_width >= MIN_RIGHT_PANEL_WIDTH);
    assert_eq!(cols_900.splitter_width, SPLITTER_TOTAL_WIDTH);
    assert_eq!(
        cols_900.sidebar_width
            + cols_900.middle_width
            + cols_900.right_width
            + cols_900.splitter_width,
        MIN_WINDOW_WIDTH
    );

    // 极端比例与非法比例回退也必须在 >= 900px 下保证不溢出且不裁切右栏
    for (s, m, r) in [
        (0.60, 0.05, 0.35),
        (0.05, 0.90, 0.05),
        (-1.0, 0.5, f64::NAN),
    ] {
        let mut custom = LayoutSnapshot::default_main();
        custom.sidebar_ratio = s;
        custom.middle_ratio = m;
        custom.right_ratio = r;
        for width in [900_u32, 1024, 1280] {
            let cols = custom.resolve_column_widths(width);
            assert!(cols.sidebar_width >= MIN_SIDEBAR_WIDTH);
            assert!(cols.middle_width >= MIN_MIDDLE_WIDTH);
            assert!(cols.right_width >= MIN_RIGHT_PANEL_WIDTH);
            assert_eq!(
                cols.sidebar_width + cols.middle_width + cols.right_width + cols.splitter_width,
                width
            );
        }
    }
}

#[test]
fn contract_ipc_diagnostic_sanitization_redacts_secrets() {
    let raw = "fatal: 'https://user:supersecret@example.com/repo.git' Bearer abc.def.ghi token=tok123 sk-proj-abcdef123456 ghp_abcdef1234567890";
    let cleaned = sanitize_diagnostic(raw);
    for secret in [
        "supersecret",
        "abc.def.ghi",
        "tok123",
        "sk-proj-abcdef123456",
        "ghp_abcdef1234567890",
    ] {
        assert!(
            !cleaned.contains(secret),
            "leaked secret {secret} in {cleaned}"
        );
    }

    // JSON 凭据模式与带空格赋值模式脱敏
    let extended_raw = r#"{"token":"tok_j1","password": "pw_j2","apiKey" : "ak_j3",'secret': 'sec_j4',"clientSecret":"cs_j5","accessToken":"at_j6","refreshToken":"rt_j7","authorization":"Bearer jwt_j8",\"api_key\":\"ak_j9\"} token = tok_s1 password = "pw_s2" api_key : ak_s3 authorization = Token auth_s4 tokenizer = safe_tok"#;
    let extended_cleaned = sanitize_diagnostic(extended_raw);
    for secret in [
        "tok_j1", "pw_j2", "ak_j3", "sec_j4", "cs_j5", "at_j6", "rt_j7", "jwt_j8", "ak_j9",
        "tok_s1", "pw_s2", "ak_s3", "auth_s4",
    ] {
        assert!(
            !extended_cleaned.contains(secret),
            "leaked secret {secret} in {extended_cleaned}"
        );
    }
    assert!(extended_cleaned.contains("tokenizer = safe_tok"));

    let err = AppError::git_error(
        raw,
        Some(128),
        Some(raw.to_string()),
        Some("op-git-1".to_string()),
        Some(14),
        Some(9),
    );
    assert_eq!(err.code, AppErrorCode::GitCliFailed);
    assert!(!err.message.contains("supersecret"));
    assert_eq!(err.operation_id.as_deref(), Some("op-git-1"));
    assert_eq!(err.latest_state_version, Some(14));
    assert_eq!(err.latest_index_version, Some(9));
    let err_json = serde_json::to_value(&err).unwrap();
    assert_eq!(err_json["latestStateVersion"], json!(14));
    assert_eq!(err_json["latestIndexVersion"], json!(9));
    assert_eq!(serde_json::from_value::<AppError>(err_json).unwrap(), err);

    let cancel_err = AppError::cancelled(
        Some("op-cancel-1".to_string()),
        "user cancelled",
        Some(15),
        Some(10),
    );
    assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
    assert_eq!(cancel_err.operation_id.as_deref(), Some("op-cancel-1"));
    assert_eq!(cancel_err.latest_state_version, Some(15));
    assert_eq!(cancel_err.latest_index_version, Some(10));
    let cancel_json = serde_json::to_value(&cancel_err).unwrap();
    assert_eq!(cancel_json["latestStateVersion"], json!(15));
    assert_eq!(cancel_json["latestIndexVersion"], json!(10));
    assert_eq!(
        serde_json::from_value::<AppError>(cancel_json).unwrap(),
        cancel_err
    );
}

#[test]
fn contract_ipc_bidirectional_smoke_dispatch() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime must initialize");
    rt.block_on(async {
        let ping_out = dispatch_ipc_smoke(
            "ping",
            json!({ "request": { "nonce": "smoke-bidir-1" } }),
            None,
        )
        .await
        .expect("ping smoke must succeed");
        assert_eq!(ping_out["pong"], json!("pong"));
        assert_eq!(ping_out["nonce"], json!("smoke-bidir-1"));

        let bootstrap_out =
            dispatch_ipc_smoke("app_bootstrap", json!({}), Some(std::env::temp_dir()))
                .await
                .expect("app_bootstrap smoke with valid dir must succeed");
        assert_eq!(bootstrap_out["appName"], json!("Turret"));
        assert_eq!(bootstrap_out["defaultLayout"]["sidebarWidth"], json!(240));
        assert_eq!(
            bootstrap_out["defaultLayout"]["rightPanelWidth"],
            json!(480)
        );
        assert_eq!(
            bootstrap_out["defaultLayout"]["sidebarRatio"],
            json!(0.1875)
        );
        assert_eq!(bootstrap_out["defaultLayout"]["middleRatio"], json!(0.4375));
        assert_eq!(bootstrap_out["defaultLayout"]["rightRatio"], json!(0.375));

        let bootstrap_err = dispatch_ipc_smoke("app_bootstrap", json!({}), None)
            .await
            .expect_err("app_bootstrap without app_data_dir must return structured IoError");
        assert_eq!(bootstrap_err.code, AppErrorCode::IoError);

        // 10B.1 已接入真实 RepoManager：不存在路径与未注册 repoId 均返回 InvalidInput
        // （10P 契约无 NotFound 变体，未注册 repoId 按 RepoManager::get_handle 规范返回 InvalidInput）
        let repo_open_err =
            dispatch_ipc_smoke("repo_open", json!({ "path": "/tmp/nonexistent" }), None)
                .await
                .expect_err("repo_open with nonexistent path must return structured InvalidInput");
        assert_eq!(repo_open_err.code, AppErrorCode::InvalidInput);

        let repo_snapshot_err = dispatch_ipc_smoke(
            "repo_get_snapshot",
            json!({ "repoId": "repo-1" }),
            None,
        )
        .await
        .expect_err(
            "repo_get_snapshot with unregistered repoId must return structured InvalidInput",
        );
        assert_eq!(repo_snapshot_err.code, AppErrorCode::InvalidInput);

        let golden = load_fixture(IPC_GOLDEN_FIXTURE);

        // 10C.1 已接入真实 Git CLI 写引擎：未注册 repo-1 返回 InvalidInput
        let stage_paths_err = dispatch_ipc_smoke(
            "repo_stage_paths",
            json!({ "request": golden["writeRequests"]["stagePaths"] }),
            None,
        )
        .await
        .expect_err(
            "repo_stage_paths with unregistered repoId must return structured InvalidInput",
        );
        assert_eq!(stage_paths_err.code, AppErrorCode::InvalidInput);

        let unstage_paths_err = dispatch_ipc_smoke(
            "repo_unstage_paths",
            json!({ "request": golden["writeRequests"]["unstagePaths"] }),
            None,
        )
        .await
        .expect_err(
            "repo_unstage_paths with unregistered repoId must return structured InvalidInput",
        );
        assert_eq!(unstage_paths_err.code, AppErrorCode::InvalidInput);

        // 10D.2 已接入真实 repo_commit 写引擎：未注册 repo-1 返回 InvalidInput
        let commit_err = dispatch_ipc_smoke(
            "repo_commit",
            json!({ "request": golden["writeRequests"]["commit"] }),
            None,
        )
        .await
        .expect_err("repo_commit with unregistered repoId must return structured InvalidInput");
        assert_eq!(commit_err.code, AppErrorCode::InvalidInput);

        // 10E.4 已接入真实 repo_get_diff / ai_generate_commit_message / ai_cancel_generation
        let diff_err = dispatch_ipc_smoke(
            "repo_get_diff",
            json!({ "request": golden["diffRequest"] }),
            None,
        )
        .await
        .expect_err("repo_get_diff with unregistered repoId must return structured InvalidInput");
        assert_eq!(diff_err.code, AppErrorCode::InvalidInput);

        let ai_generate_err = dispatch_ipc_smoke(
            "ai_generate_commit_message",
            json!({
                "request": golden["aiGenerateCommitRequest"],
                "onEvent": { "kind": "channel" }
            }),
            None,
        )
        .await
        .expect_err(
            "ai_generate_commit_message with unregistered repoId must return structured InvalidInput",
        );
        assert_eq!(ai_generate_err.code, AppErrorCode::InvalidInput);

        let ai_cancel_empty_err =
            dispatch_ipc_smoke("ai_cancel_generation", json!({ "requestId": "   " }), None)
                .await
                .expect_err(
                    "ai_cancel_generation with blank requestId must return structured InvalidInput",
                );
        assert_eq!(ai_cancel_empty_err.code, AppErrorCode::InvalidInput);

        // 10E P0-05/P0-06：对未注册/非活跃请求调用 ai_cancel_generation 必须明确返回 StaleState（绝不假成功 Ok(null)）
        let ai_cancel_missing_err = dispatch_ipc_smoke(
            "ai_cancel_generation",
            json!({ "requestId": "ai-req-1" }),
            None,
        )
        .await
        .expect_err(
            "ai_cancel_generation for unregistered/inactive requestId must return structured StaleState",
        );
        assert_eq!(ai_cancel_missing_err.code, AppErrorCode::StaleState);
        let cancel_details = ai_cancel_missing_err
            .details
            .as_ref()
            .expect("stale ai_cancel_generation error must include details");
        assert_eq!(
            cancel_details.get("reason").and_then(Value::as_str),
            Some("ai_request_not_found")
        );
        assert_eq!(
            cancel_details.get("requestId").and_then(Value::as_str),
            Some("ai-req-1")
        );

        // 10E 已接通已交付动作的 action_dispatch：view.working_copy 返回 Ok，未注册仓 repo.refresh 返回 InvalidInput
        let working_copy_action_ok = dispatch_ipc_smoke(
            "action_dispatch",
            json!({ "actionId": "view.working_copy", "repoId": null }),
            None,
        )
        .await
        .expect("10E delivered action view.working_copy must succeed");
        assert_eq!(working_copy_action_ok, json!(null));

        let missing_repo_refresh_err = dispatch_ipc_smoke(
            "action_dispatch",
            json!({ "actionId": "repo.refresh", "repoId": "repo-1" }),
            None,
        )
        .await
        .expect_err("repo.refresh on unregistered repoId must return InvalidInput");
        assert_eq!(missing_repo_refresh_err.code, AppErrorCode::InvalidInput);

        // 10F.1 / P1-09 已接通真实 layout_save / layout_load 持久化：
        // 打开真实 Git 仓库并对其工作区与 `.git/**`（config/HEAD/refs/index）执行字节级前后全量比对
        let layout_tmp = ExclusiveTempDir::new("turret-acceptance-layout-smoke")
            .expect("create isolated temp dir for layout smoke");
        let layout_data_dir = layout_tmp.path().join("app-data");
        let active_repo = support::fixtures::FixtureRepo::normal_repo(2026_0010);
        active_repo
            .verify_isolated_local_config()
            .expect("smoke fixture repo must isolate local git config");
        let before_repo_snapshot = capture_repo_files_and_git_snapshot(active_repo.path());
        assert!(
            before_repo_snapshot.contains_key("README.md")
                && before_repo_snapshot.contains_key(".git/config")
                && before_repo_snapshot.contains_key(".git/HEAD")
                && before_repo_snapshot.contains_key(".git/index")
                && before_repo_snapshot
                    .keys()
                    .any(|key| key.starts_with(".git/refs/")),
            "active smoke repo must be a real non-empty Git repository with config/HEAD/refs/index"
        );

        let opened_repo_val = dispatch_ipc_smoke(
            "repo_open",
            json!({ "path": active_repo.path().to_string_lossy() }),
            None,
        )
        .await
        .expect("repo_open on real smoke fixture repo must succeed");
        let active_repo_id = opened_repo_val["repoId"]
            .as_str()
            .expect("opened smoke repoId")
            .to_string();

        let mut layout_a = golden["defaultLayout"].clone();
        layout_a["repoId"] = json!(active_repo_id.clone());
        layout_a["sidebarWidth"] = json!(220);
        layout_a["rightPanelWidth"] = json!(440);
        layout_a["sidebarRatio"] = json!(0.20);
        layout_a["middleRatio"] = json!(0.45);
        layout_a["rightRatio"] = json!(0.35);
        layout_a["workingCopyComposerRatio"] = json!(0.32);

        let mut layout_b = golden["defaultLayout"].clone();
        layout_b["repoId"] = json!("repo-beta");
        layout_b["sidebarWidth"] = json!(260);
        layout_b["rightPanelWidth"] = json!(500);
        layout_b["sidebarRatio"] = json!(0.22);
        layout_b["middleRatio"] = json!(0.38);
        layout_b["rightRatio"] = json!(0.40);
        layout_b["workingCopyComposerRatio"] = json!(0.44);

        let save_a = dispatch_ipc_smoke(
            "layout_save",
            json!({ "layout": layout_a }),
            Some(layout_data_dir.clone()),
        )
        .await;
        let save_b = dispatch_ipc_smoke(
            "layout_save",
            json!({ "layout": layout_b }),
            Some(layout_data_dir.clone()),
        )
        .await;
        let save_inside_repo = dispatch_ipc_smoke(
            "layout_save",
            json!({ "layout": layout_a }),
            Some(active_repo.path().to_path_buf()),
        )
        .await;
        let save_inside_git = dispatch_ipc_smoke(
            "layout_save",
            json!({ "layout": layout_a }),
            Some(active_repo.path().join(".git")),
        )
        .await;
        let loaded_a_res = dispatch_ipc_smoke(
            "layout_load",
            json!({ "repoId": active_repo_id.clone(), "windowKind": "main" }),
            Some(layout_data_dir.clone()),
        )
        .await;
        let loaded_b_res = dispatch_ipc_smoke(
            "layout_load",
            json!({ "repoId": "repo-beta", "windowKind": "main" }),
            Some(layout_data_dir.clone()),
        )
        .await;
        let loaded_unset_res = dispatch_ipc_smoke(
            "layout_load",
            json!({ "repoId": "repo-gamma", "windowKind": "main" }),
            Some(layout_data_dir.clone()),
        )
        .await;

        let close_res = turret_lib::commands::repo_close(active_repo_id.clone()).await;
        assert!(
            close_res.expect("repo_close on real smoke repo must succeed"),
            "smoke repo must close cleanly"
        );

        assert_eq!(save_a.expect("layout_save for active repo must succeed"), json!(null));
        assert_eq!(save_b.expect("layout_save for repo-beta must succeed"), json!(null));
        assert_eq!(
            save_inside_repo
                .expect_err("layout_save into active Git worktree must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            save_inside_git
                .expect_err("layout_save into active .git directory must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );

        let loaded_a: LayoutSnapshot =
            serde_json::from_value(loaded_a_res.expect("layout_load for active repo must succeed"))
                .expect("decode active repo layout");
        let expected_a: LayoutSnapshot =
            serde_json::from_value(layout_a).expect("decode expected active repo layout");
        assert_eq!(loaded_a, expected_a);

        let loaded_b: LayoutSnapshot =
            serde_json::from_value(loaded_b_res.expect("layout_load for repo-beta must succeed"))
                .expect("decode repo-beta layout");
        let expected_b: LayoutSnapshot =
            serde_json::from_value(layout_b).expect("decode expected repo-beta layout");
        assert_eq!(loaded_b, expected_b);
        assert_ne!(
            loaded_a.working_copy_composer_ratio,
            loaded_b.working_copy_composer_ratio
        );

        let loaded_unset: LayoutSnapshot = serde_json::from_value(
            loaded_unset_res.expect("layout_load for unset repo-gamma must fallback to default"),
        )
        .expect("decode fallback layout");
        let mut expected_unset = LayoutSnapshot::default_main();
        expected_unset.repo_id = Some("repo-gamma".to_string());
        assert_eq!(loaded_unset, expected_unset);

        assert!(layout_data_dir.join("layout-store.json").is_file());
        let after_repo_snapshot = capture_repo_files_and_git_snapshot(active_repo.path());
        assert_eq!(
            after_repo_snapshot.keys().collect::<Vec<_>>(),
            before_repo_snapshot.keys().collect::<Vec<_>>(),
            "layout persistence must never add or remove files inside the opened Git repository"
        );
        assert_eq!(
            after_repo_snapshot, before_repo_snapshot,
            "layout persistence and read-only smoke must keep working tree and .git/config, HEAD, refs, index byte-for-byte identical"
        );

        // 10F.2 已接通 media.release:<previewHandle> 路由
        let media_release_ok = dispatch_ipc_smoke(
            "action_dispatch",
            json!({ "actionId": "media.release:preview://smoke/v1-1/new/1", "repoId": null }),
            None,
        )
        .await
        .expect("action_dispatch media.release with handle must succeed");
        assert_eq!(media_release_ok, json!(null));

        let media_release_empty_err = dispatch_ipc_smoke(
            "action_dispatch",
            json!({ "actionId": "media.release:", "repoId": null }),
            None,
        )
        .await
        .expect_err("action_dispatch media.release with empty handle must return InvalidInput");
        assert_eq!(media_release_empty_err.code, AppErrorCode::InvalidInput);

        let unimplemented_cases: Vec<(&str, Value)> = vec![(
            "action_dispatch",
            json!({ "actionId": "view.history", "repoId": null }),
        )];

        for (cmd, payload) in unimplemented_cases {
            let err = dispatch_ipc_smoke(cmd, payload, None)
                .await
                .expect_err("10P unimplemented command must return NotImplemented");
            assert_eq!(
                err.code,
                AppErrorCode::NotImplemented,
                "unexpected error code for {cmd}"
            );
        }

        // 缺少 onEvent 参数时必须触发 SerializationError（验证 argKeys: ["request", "onEvent"] 契约）
        let missing_channel_err = dispatch_ipc_smoke(
            "ai_generate_commit_message",
            json!({ "request": golden["aiGenerateCommitRequest"] }),
            None,
        )
        .await
        .expect_err("ai_generate_commit_message without onEvent must fail deserialization");
        assert_eq!(missing_channel_err.code, AppErrorCode::SerializationError);

        // 验证共享 IPC 冒烟报告生成函数（供 TURRET_IPC_SMOKE=1 真实运行路径共用）
        let report = execute_ipc_smoke_report(
            Ok(std::env::temp_dir()),
            Some("main".to_string()),
            "acceptance-test",
        )
        .await
        .expect("execute_ipc_smoke_report must succeed");
        assert!(report.passed);
        assert_eq!(report.registered_command_count, 40);
        assert_eq!(report.main_window_label.as_deref(), Some("main"));
        assert_eq!(report.ping.pong, "pong");
        assert_eq!(report.bootstrap.app_name, "Turret");
        assert_eq!(report.repo_commit_error_code, AppErrorCode::InvalidInput);
        assert_eq!(report.ai_generate_error_code, AppErrorCode::InvalidInput);
        assert_eq!(
            report.layout_900px.sidebar_width
                + report.layout_900px.middle_width
                + report.layout_900px.right_width
                + report.layout_900px.splitter_width,
            MIN_WINDOW_WIDTH
        );
    });
}
