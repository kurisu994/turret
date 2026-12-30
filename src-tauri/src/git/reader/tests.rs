use crate::ipc::DiffTruncatedReason;
use crate::platform;
use crate::thresholds::DIFF_CHUNK_MAX_BYTES;

use crate::env_fix::CancellationToken;
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::ipc::validate_commit_diff_request;
use crate::ipc::AmendBaselineRequest;
use crate::ipc::AppError;
use crate::ipc::CommitDetailRequest;
use crate::ipc::CommitFileEntry;
use crate::ipc::CommitHistoryCursor;
use crate::ipc::CommitHistoryRequest;
use crate::ipc::CommitSummaryEntry;
use crate::ipc::DiffBasis;
use crate::ipc::DiffChunkSlice;
use crate::ipc::DiffKind;
use crate::ipc::DiffLine;
use crate::ipc::DiffLineKind;
use crate::ipc::DiffRequest;
use crate::ipc::FileChangeStatus;
use crate::ipc::HeadKind;
use crate::ipc::ListRefsRequest;
use crate::ipc::RefAheadBehind;
use crate::ipc::RefKind;
use crate::ipc::RepoOperationKind;
use crate::ipc::RepoSnapshot;
use crate::platform::ExclusiveTempDir;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use std::process::Command;

use crate::ipc::AppErrorCode;
use crate::platform::PlatformTarget;

use super::*;

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio current_thread runtime")
        .block_on(fut)
}

fn isolated_global_config_path() -> &'static str {
    match platform::current_platform() {
        PlatformTarget::Windows => "NUL",
        PlatformTarget::MacOs | PlatformTarget::Linux => "/dev/null",
    }
}

fn run_git_fixture(dir: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(platform::default_git_program(platform::current_platform()));
    cmd.args(args).current_dir(dir);
    platform::strip_inherited_git_env(&mut cmd);
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", isolated_global_config_path())
        .env("GIT_AUTHOR_NAME", "Turret Test")
        .env("GIT_AUTHOR_EMAIL", "test@turret.local")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Turret Test")
        .env("GIT_COMMITTER_EMAIL", "test@turret.local")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    cmd.output().expect("execute fixture git command")
}

fn assert_git_ok(dir: &Path, args: &[&str]) -> String {
    let out = run_git_fixture(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed (code={:?}): stdout={} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_fixture_repo(prefix: &str) -> ExclusiveTempDir {
    let dir = ExclusiveTempDir::new_or_panic(prefix);
    assert_git_ok(dir.path(), &["init"]);
    assert_git_ok(
        dir.path(),
        &["config", "--local", "user.name", "Turret Test"],
    );
    assert_git_ok(
        dir.path(),
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(dir.path(), &["config", "--local", "core.autocrlf", "false"]);
    dir
}

fn write_file_rel(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(&full, bytes).expect("write fixture file");
}

#[test]
fn sha256_matches_nist_standard_vectors() {
    let mut h_empty = Sha256::new();
    h_empty.update(b"");
    assert_eq!(
        h_empty.finalize_hex(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );

    let mut h_abc = Sha256::new();
    h_abc.update(b"abc");
    assert_eq!(
        h_abc.finalize_hex(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    // 56 字节输入（恰好跨越单块 55 字节填充阈值，触发双块填充路径）
    let mut h_56 = Sha256::new();
    h_56.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
    assert_eq!(
        h_56.finalize_hex(),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );

    // 验证分片流式更新与单次整块更新结果完全一致
    let payload: Vec<u8> = (0..10_000).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
    let mut h_whole = Sha256::new();
    h_whole.update(&payload);
    let mut h_chunked = Sha256::new();
    for chunk in payload.chunks(17) {
        h_chunked.update(chunk);
    }
    assert_eq!(h_whole.finalize_hex(), h_chunked.finalize_hex());
}

#[test]
fn repo_path_encoding_is_collision_free_and_lossless_for_gitraw_literals_and_non_utf8() {
    // 普通 UTF-8 原样保持
    assert_eq!(encode_repo_path_bytes(b"src/main.rs"), "src/main.rs");
    assert_eq!(
        decode_repo_path_bytes("src/main.rs").expect("decode normal utf8"),
        b"src/main.rs"
    );

    // 字面文件名 `gitraw:ff` 与原始非 UTF-8 字节 `[0xff]` 永不碰撞且双向无损
    let lit_encoded = encode_repo_path_bytes(b"gitraw:ff");
    let raw_encoded = encode_repo_path_bytes(&[0xff]);
    assert_eq!(lit_encoded, "gitraw:lit:gitraw:ff");
    assert_eq!(raw_encoded, "gitraw:ff");
    assert_ne!(lit_encoded, raw_encoded);
    assert_eq!(
        decode_repo_path_bytes(&lit_encoded).expect("decode gitraw literal"),
        b"gitraw:ff"
    );
    assert_eq!(
        decode_repo_path_bytes(&raw_encoded).expect("decode raw 0xff"),
        vec![0xff]
    );

    // 嵌套 `gitraw:lit:` 字面前缀同样完全可逆不碰撞
    let nested_lit = encode_repo_path_bytes(b"gitraw:lit:x");
    assert_eq!(nested_lit, "gitraw:lit:gitraw:lit:x");
    assert_eq!(
        decode_repo_path_bytes(&nested_lit).expect("decode nested gitraw:lit:"),
        b"gitraw:lit:x"
    );

    // 非法 hex 或空转义返回 InvalidInput
    assert_eq!(
        decode_repo_path_bytes("gitraw:")
            .expect_err("empty hex")
            .code,
        AppErrorCode::InvalidInput
    );
    assert_eq!(
        decode_repo_path_bytes("gitraw:lit:")
            .expect_err("empty lit")
            .code,
        AppErrorCode::InvalidInput
    );
    assert_eq!(
        decode_repo_path_bytes("gitraw:zz")
            .expect_err("invalid hex")
            .code,
        AppErrorCode::InvalidInput
    );

    // 校验 display_path 保留字面文件名而不暴露内部转义前缀
    let (rp, dp) = format_repo_and_display_path(b"gitraw:ff");
    assert_eq!(rp, "gitraw:lit:gitraw:ff");
    assert_eq!(dp, "gitraw:ff");
}

#[test]
fn porcelain_z_parser_covers_all_statuses_renames_copies_conflicts_and_raw_bytes() {
    let mut stream = Vec::new();
    stream.extend_from_slice(b"A  added.txt\0");
    stream.extend_from_slice(b"MM partial.rs\0");
    stream.extend_from_slice(b" D deleted_wt.txt\0");
    stream.extend_from_slice(b"TM symlink_like.txt\0");
    stream.extend_from_slice(b"?? new_untracked.md\0");
    stream.extend_from_slice(b"RM src/new_name.rs\0src/old_name.rs\0");
    stream.extend_from_slice(b"C  docs/copy.md\0docs/origin.md\0");
    stream.extend_from_slice(b"UU conflict_uu.txt\0");
    stream.extend_from_slice(b"AA conflict_aa.txt\0");
    stream.extend_from_slice(b"DD conflict_dd.txt\0");
    stream.extend_from_slice(b"AU conflict_au.txt\0");
    stream.extend_from_slice(b"UD conflict_ud.txt\0");
    stream.extend_from_slice(b"UA conflict_ua.txt\0");
    stream.extend_from_slice(b"DU conflict_du.txt\0");
    stream.extend_from_slice(b"R  dir/new_\xff\xfe.bin\0dir/old_\x80\x81.bin\0");
    stream.extend_from_slice(b"!! ignored.log\0");

    let parsed = parse_porcelain_v1_z_entries(&stream).expect("parse porcelain-z");
    assert!(parsed.has_staged_changes);
    assert!(parsed.has_unstaged_changes);
    assert_eq!(parsed.files.len(), 15);
    assert_eq!(parsed.conflicted_paths.len(), 7);

    assert_eq!(parsed.files[0].repo_path, "added.txt");
    assert_eq!(parsed.files[0].index_status, FileChangeStatus::Added);
    assert_eq!(
        parsed.files[0].worktree_status,
        FileChangeStatus::Unmodified
    );
    assert!(!is_partially_staged(&parsed.files[0]));

    assert_eq!(parsed.files[1].repo_path, "partial.rs");
    assert_eq!(parsed.files[1].index_status, FileChangeStatus::Modified);
    assert_eq!(parsed.files[1].worktree_status, FileChangeStatus::Modified);
    assert!(is_partially_staged(&parsed.files[1]));

    assert_eq!(parsed.files[2].index_status, FileChangeStatus::Unmodified);
    assert_eq!(parsed.files[2].worktree_status, FileChangeStatus::Deleted);
    assert!(!is_partially_staged(&parsed.files[2]));

    assert_eq!(parsed.files[3].index_status, FileChangeStatus::TypeChanged);
    assert_eq!(parsed.files[3].worktree_status, FileChangeStatus::Modified);
    assert!(is_partially_staged(&parsed.files[3]));

    assert_eq!(parsed.files[4].index_status, FileChangeStatus::Untracked);
    assert_eq!(parsed.files[4].worktree_status, FileChangeStatus::Untracked);
    assert!(!is_partially_staged(&parsed.files[4]));

    assert_eq!(parsed.files[5].repo_path, "src/new_name.rs");
    assert_eq!(
        parsed.files[5].display_path,
        platform::format_display_path("src/new_name.rs", platform::current_platform())
    );
    assert_eq!(parsed.files[5].old_path.as_deref(), Some("src/old_name.rs"));
    assert_eq!(parsed.files[5].index_status, FileChangeStatus::Renamed);
    assert_eq!(parsed.files[5].worktree_status, FileChangeStatus::Modified);
    assert!(is_partially_staged(&parsed.files[5]));

    assert_eq!(parsed.files[6].repo_path, "docs/copy.md");
    assert_eq!(parsed.files[6].old_path.as_deref(), Some("docs/origin.md"));
    assert_eq!(parsed.files[6].index_status, FileChangeStatus::Copied);
    assert_eq!(
        parsed.files[6].worktree_status,
        FileChangeStatus::Unmodified
    );
    assert!(!is_partially_staged(&parsed.files[6]));

    for conflict_entry in &parsed.files[7..14] {
        assert!(conflict_entry.is_conflicted);
        assert_eq!(conflict_entry.index_status, FileChangeStatus::Conflicted);
        assert_eq!(conflict_entry.worktree_status, FileChangeStatus::Conflicted);
        assert!(!is_partially_staged(conflict_entry));
    }

    let raw_entry = &parsed.files[14];
    assert!(raw_entry.repo_path.starts_with(RAW_PATH_HEX_PREFIX));
    assert_eq!(
        decode_repo_path_bytes(&raw_entry.repo_path).expect("decode raw path"),
        b"dir/new_\xff\xfe.bin"
    );
    let raw_old = raw_entry
        .old_path
        .as_deref()
        .expect("raw rename must carry old_path");
    assert_eq!(
        decode_repo_path_bytes(raw_old).expect("decode raw old path"),
        b"dir/old_\x80\x81.bin"
    );
    assert!(!raw_entry.display_path.is_empty());

    let truncated = b"R  only_new.rs\0";
    assert!(parse_porcelain_v1_z_entries(truncated).is_err());
}

#[test]
fn rm_cached_keeping_worktree_file_merges_deleted_and_untracked_into_single_partial_entry() {
    // 1. 解析器直接验证两种出现顺序（D 在前或 ?? 在前）均合并为单条半选记录
    let parsed_d_first =
        parse_porcelain_v1_z_entries(b"D  kept.txt\0?? kept.txt\0").expect("merge D then ??");
    assert_eq!(parsed_d_first.files.len(), 1);
    assert_eq!(parsed_d_first.files[0].repo_path, "kept.txt");
    assert_eq!(
        parsed_d_first.files[0].index_status,
        FileChangeStatus::Deleted
    );
    assert_eq!(
        parsed_d_first.files[0].worktree_status,
        FileChangeStatus::Untracked
    );
    assert!(is_partially_staged(&parsed_d_first.files[0]));
    assert!(parsed_d_first.has_staged_changes);
    assert!(parsed_d_first.has_unstaged_changes);

    let parsed_q_first =
        parse_porcelain_v1_z_entries(b"?? kept.txt\0D  kept.txt\0").expect("merge ?? then D");
    assert_eq!(parsed_q_first.files.len(), 1);
    assert_eq!(
        parsed_q_first.files[0].index_status,
        FileChangeStatus::Deleted
    );
    assert_eq!(
        parsed_q_first.files[0].worktree_status,
        FileChangeStatus::Untracked
    );
    assert!(is_partially_staged(&parsed_q_first.files[0]));

    // 2. 真实 Git 仓库 `git rm --cached` 保留工作区文件端到端验证
    let repo = init_fixture_repo("turret-reader-rm-cached");
    let root = repo.path();
    write_file_rel(root, "kept.txt", b"still in worktree\n");
    assert_git_ok(root, &["add", "kept.txt"]);
    assert_git_ok(root, &["commit", "-m", "initial"]);
    assert_git_ok(root, &["rm", "--cached", "kept.txt"]);

    let env_state = EnvFixState::new();
    let scan = block_on(scan_repo_snapshot(
        "repo-rm-cached",
        root,
        1,
        1,
        &env_state,
        None,
    ))
    .expect("scan after git rm --cached");

    assert_eq!(scan.snapshot.files.len(), 1);
    let entry = &scan.snapshot.files[0];
    assert_eq!(entry.repo_path, "kept.txt");
    assert_eq!(entry.index_status, FileChangeStatus::Deleted);
    assert_eq!(entry.worktree_status, FileChangeStatus::Untracked);
    assert!(is_partially_staged(entry));
    assert!(scan.snapshot.allowed_actions.has_staged_changes);
    assert!(scan.snapshot.allowed_actions.can_commit);
    assert!(scan.snapshot.allowed_actions.can_stage);
    assert!(scan.snapshot.allowed_actions.can_unstage);
}

#[test]
fn literal_pathspecs_prevent_glob_expansion_and_escape_paths_are_rejected() {
    let repo = init_fixture_repo("turret-reader-literal-pathspec");
    let root = repo.path();
    write_file_rel(root, "alpha.rs", b"fn a() {}\n");
    write_file_rel(root, "beta.rs", b"fn b() {}\n");
    assert_git_ok(root, &["add", "."]);
    assert_git_ok(root, &["commit", "-m", "init rs files"]);

    write_file_rel(root, "alpha.rs", b"fn a() { let _ = 1; }\n");
    write_file_rel(root, "beta.rs", b"fn b() { let _ = 2; }\n");

    let env_state = EnvFixState::new();

    // `*.rs` 作为字面量路径，绝不能通配展开匹配 alpha.rs / beta.rs
    let glob_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("*.rs"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("literal *.rs query must not expand glob");
    assert!(
        glob_diff.raw_bytes.is_empty(),
        "*.rs must not match alpha.rs/beta.rs, got: {}",
        String::from_utf8_lossy(&glob_diff.raw_bytes)
    );

    // 越界路径、绝对路径、盘符前缀、空路径、含 NUL 字节路径一律拒绝返回 InvalidInput
    for bad_path in [
        "",
        "../secret",
        "..\\secret",
        "sub/../../secret",
        "/etc/passwd",
        "C:/Windows/win.ini",
        "a//b.rs",
        "./alpha.rs",
        "gitraw:610062",
    ] {
        let err = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some(bad_path),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect_err(&format!("bad path '{bad_path}' must be rejected"));
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }
}

#[test]
fn untracked_file_raw_diff_handles_text_empty_and_binary_files() {
    let repo = init_fixture_repo("turret-reader-untracked-diff");
    let root = repo.path();
    write_file_rel(root, "base.txt", b"base\n");
    assert_git_ok(root, &["add", "base.txt"]);
    assert_git_ok(root, &["commit", "-m", "base"]);

    write_file_rel(root, "new_text.txt", b"hello untracked\nsecond line");
    write_file_rel(root, "new_empty.txt", b"");
    write_file_rel(
        root,
        "new_bin.dat",
        &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x01, 0x02],
    );

    let env_state = EnvFixState::new();

    // 1. 非空文本未跟踪文件：输出完整新增 unified diff（含无末尾换行标记）
    let text_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("new_text.txt"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("untracked text diff");
    let text_str = String::from_utf8_lossy(&text_diff.raw_bytes);
    assert!(text_str.contains("diff --git a/new_text.txt b/new_text.txt"));
    assert!(text_str.contains("new file mode "));
    assert!(text_str.contains("--- /dev/null\n+++ b/new_text.txt\n"));
    assert!(text_str.contains("+hello untracked\n+second line"));
    assert!(text_str.contains("\\ No newline at end of file"));

    // 2. 空未跟踪文件：输出合法 new file mode header，不再返回 0 字节
    let empty_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("new_empty.txt"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("untracked empty diff");
    assert!(!empty_diff.raw_bytes.is_empty());
    let empty_str = String::from_utf8_lossy(&empty_diff.raw_bytes);
    assert!(empty_str.contains("diff --git a/new_empty.txt b/new_empty.txt"));
    assert!(empty_str.contains("new file mode "));

    // 3. 二进制未跟踪文件：输出 `Binary files /dev/null and b/<path> differ`
    let bin_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("new_bin.dat"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("untracked binary diff");
    let bin_str = String::from_utf8_lossy(&bin_diff.raw_bytes);
    assert!(bin_str.contains("new file mode "));
    assert!(bin_str.contains("Binary files /dev/null and b/new_bin.dat differ"));
}

#[test]
fn fixed_index_snapshot_serves_original_snapshot_diff_or_stale_state_after_external_index_mutation()
{
    let repo = init_fixture_repo("turret-reader-fixed-snapshot-isolation");
    let root = repo.path();
    write_file_rel(root, "a.txt", b"base\n");
    assert_git_ok(root, &["add", "a.txt"]);
    assert_git_ok(root, &["commit", "-m", "base commit"]);

    // 暂存 v1 并在工作区再改一版
    write_file_rel(root, "a.txt", b"base\nstaged_v1\n");
    assert_git_ok(root, &["add", "a.txt"]);
    write_file_rel(root, "a.txt", b"base\nstaged_v1\nworktree_v1\n");

    let env_state = EnvFixState::new();
    let scan1 = block_on(scan_repo_snapshot(
        "repo-fixed-1",
        root,
        1,
        1,
        &env_state,
        None,
    ))
    .expect("initial scan");
    let fixed_v1 = scan1.fixed_index_snapshot.clone();
    assert!(fixed_v1.snapshot_id.starts_with("snap-"));
    assert!(fixed_v1
        .entries
        .iter()
        .any(|e| e.repo_path == "a.txt" && e.stage == 0 && e.mode == 0o100644));
    assert!(!scan1.worktree_fingerprint.is_empty());

    // 同状态连续编辑内容 -> worktree_fingerprint 必然变化（P1-06 支撑）
    write_file_rel(root, "a.txt", b"base\nstaged_v1\nworktree_v2\n");
    let scan_wt2 = block_on(scan_repo_snapshot(
        "repo-fixed-1",
        root,
        2,
        1,
        &env_state,
        None,
    ))
    .expect("second scan after same-status edit");
    assert_ne!(
        scan_wt2.worktree_fingerprint, scan1.worktree_fingerprint,
        "worktree_fingerprint must change when modified file content changes"
    );

    // 外部悄悄改写 Index：覆盖 a.txt 为 v2 且新增暂存 b.txt
    write_file_rel(root, "a.txt", b"base\nstaged_v2_external\n");
    write_file_rel(root, "b.txt", b"external_added\n");
    assert_git_ok(root, &["add", "a.txt", "b.txt"]);

    // 1. 持旧固定快照读单路径 Staged Diff：仍精确返回原快照 v1 差异，绝不混入 staged_v2_external
    let fixed_staged_a = block_on(read_raw_diff_for_fixed_snapshot(
        &fixed_v1,
        RawDiffBasis::Staged,
        Some("a.txt"),
        &env_state,
        None,
    ))
    .expect("fixed snapshot staged diff for a.txt");
    let staged_a_text = String::from_utf8_lossy(&fixed_staged_a.raw_bytes);
    assert!(staged_a_text.contains("+staged_v1"), "got: {staged_a_text}");
    assert!(
        !staged_a_text.contains("staged_v2_external"),
        "must not leak mutated index: {staged_a_text}"
    );

    // 2. 持旧固定快照读原未暂存的 b.txt Staged Diff：返回空，绝不返回外部新暂存内容
    let fixed_staged_b = block_on(read_raw_diff_for_fixed_snapshot(
        &fixed_v1,
        RawDiffBasis::Staged,
        Some("b.txt"),
        &env_state,
        None,
    ))
    .expect("fixed snapshot staged diff for b.txt");
    assert!(fixed_staged_b.raw_bytes.is_empty());

    // 3. 持旧固定快照读全仓 Staged Diff：仅包含原快照 a.txt(+staged_v1)，不含 b.txt 与 staged_v2_external
    let fixed_staged_all = block_on(read_raw_diff_for_fixed_snapshot(
        &fixed_v1,
        RawDiffBasis::Staged,
        None,
        &env_state,
        None,
    ))
    .expect("fixed snapshot whole-repo staged diff");
    let staged_all_text = String::from_utf8_lossy(&fixed_staged_all.raw_bytes);
    assert!(staged_all_text.contains("+staged_v1"));
    assert!(!staged_all_text.contains("staged_v2_external"));
    assert!(!staged_all_text.contains("external_added"));

    // 4. 持旧固定快照读单路径 Unstaged Diff：对比旧固定 blob(staged_v1) 与当前工作区(staged_v2_external)
    let fixed_unstaged_a = block_on(read_raw_diff_for_fixed_snapshot(
        &fixed_v1,
        RawDiffBasis::Unstaged,
        Some("a.txt"),
        &env_state,
        None,
    ))
    .expect("fixed snapshot single-path unstaged diff");
    let unstaged_a_text = String::from_utf8_lossy(&fixed_unstaged_a.raw_bytes);
    assert!(
        unstaged_a_text.contains("-staged_v1"),
        "got: {unstaged_a_text}"
    );
    assert!(
        unstaged_a_text.contains("+staged_v2_external"),
        "got: {unstaged_a_text}"
    );

    // 5. 持旧固定快照读全仓 Unstaged Diff：外部已改写 Index，必须明确返回 StaleState
    let whole_unstaged_err = block_on(read_raw_diff_for_fixed_snapshot(
        &fixed_v1,
        RawDiffBasis::Unstaged,
        None,
        &env_state,
        None,
    ))
    .expect_err("whole-repo unstaged diff on mutated index must return StaleState");
    assert_eq!(whole_unstaged_err.code, AppErrorCode::StaleState);

    // 6. 对象被清理（模拟缺失 blob OID）：必须明确返回 StaleState
    let mut missing_obj_snapshot = fixed_v1;
    let entry_a = missing_obj_snapshot
        .entries
        .iter_mut()
        .find(|e| e.repo_path == "a.txt")
        .expect("fixed snapshot must contain a.txt entry");
    entry_a.blob_oid = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string();
    let missing_err = block_on(read_raw_diff_for_fixed_snapshot(
        &missing_obj_snapshot,
        RawDiffBasis::Staged,
        Some("a.txt"),
        &env_state,
        None,
    ))
    .expect_err("missing fixed snapshot blob object must return StaleState");
    assert_eq!(missing_err.code, AppErrorCode::StaleState);
}

#[test]
fn safe_gitattributes_probe_enforces_size_limit_and_cancellation() {
    let repo = init_fixture_repo("turret-reader-safe-attrs");
    let root = repo.path();
    let canon_root = fs::canonicalize(root).expect("canonicalize root");

    // 写入超过 256 KiB 的超大 .gitattributes：安全读取应跳过而不无界读取
    let mut huge = vec![b'#'; (MAX_GITATTRIBUTES_FILE_BYTES as usize) + 1024];
    huge.extend_from_slice(b"\n*.huge filter=hugefilter\n");
    write_file_rel(root, ".gitattributes", &huge);

    // 在子目录写入合规大小的 .gitattributes：正常解析
    write_file_rel(root, "sub/.gitattributes", b"*.ok filter=okfilter\n");

    let filters = collect_attributes_filters_from_files_safe(
        &canon_root,
        &canon_root.join(".git"),
        &canon_root.join(".git"),
        None,
        None,
    )
    .expect("safe attributes scan succeeds");
    assert!(filters.contains(&"okfilter".to_string()));
    assert!(!filters.contains(&"hugefilter".to_string()));

    // 已触发取消令牌时立即返回 Cancelled
    let token = CancellationToken::new();
    token.cancel();
    let err = collect_attributes_filters_from_files_safe(
        &canon_root,
        &canon_root.join(".git"),
        &canon_root.join(".git"),
        None,
        Some(&token),
    )
    .expect_err("cancelled attributes scan must return Cancelled");
    assert_eq!(err.code, AppErrorCode::Cancelled);
}

#[test]
fn staged_diff_lfs_detection_is_not_polluted_by_worktree_tampering() {
    let repo = init_fixture_repo("turret-reader-staged-lfs-isolation");
    let root = repo.path();
    write_file_rel(root, "doc.txt", b"initial plain text\n");
    assert_git_ok(root, &["add", "doc.txt"]);
    assert_git_ok(root, &["commit", "-m", "init"]);

    // 暂存普通文本修改
    write_file_rel(root, "doc.txt", b"initial plain text\nstaged plain text\n");
    assert_git_ok(root, &["add", "doc.txt"]);

    // 仅在工作区将 doc.txt 篡改为 LFS 指针文本，并在工作区写入未暂存的 .gitattributes
    let fake_lfs_pointer = concat!(
        "version https://git-lfs.github.com/spec/v1\n",
        "oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n",
        "size 12345\n",
    );
    write_file_rel(root, "doc.txt", fake_lfs_pointer.as_bytes());
    write_file_rel(root, ".gitattributes", b"doc.txt filter=lfs diff=lfs\n");

    let env_state = EnvFixState::new();
    let staged = block_on(read_raw_diff(
        root,
        RawDiffBasis::Staged,
        Some("doc.txt"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("staged diff must succeed");
    assert!(
        !staged.fallback.detected_lfs_pointer,
        "Staged diff must NOT be polluted by worktree LFS pointer"
    );
    assert!(
        staged.fallback.detected_attributes_filters.is_empty(),
        "Staged diff must NOT read unstaged worktree .gitattributes"
    );

    let unstaged = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("doc.txt"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("unstaged diff must succeed");
    assert!(
        unstaged.fallback.detected_lfs_pointer,
        "Unstaged diff should detect worktree LFS pointer"
    );
}

#[test]
fn color_ui_always_does_not_inject_ansi_escapes_into_raw_diff() {
    let repo = init_fixture_repo("turret-reader-no-color");
    let root = repo.path();
    write_file_rel(root, "sample.txt", b"line 1\n");
    assert_git_ok(root, &["add", "sample.txt"]);
    assert_git_ok(root, &["commit", "-m", "init"]);

    assert_git_ok(root, &["config", "--local", "color.ui", "always"]);
    assert_git_ok(root, &["config", "--local", "color.diff", "always"]);

    write_file_rel(root, "sample.txt", b"line 1\nline 2 staged\n");
    assert_git_ok(root, &["add", "sample.txt"]);
    write_file_rel(root, "sample.txt", b"line 1\nline 2 staged\nline 3 wt\n");

    let env_state = EnvFixState::new();
    let staged = block_on(read_raw_diff(
        root,
        RawDiffBasis::Staged,
        Some("sample.txt"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("staged diff with color.ui=always");
    assert!(
        !staged.raw_bytes.contains(&0x1b),
        "Staged raw diff must not contain ANSI escape codes"
    );
    assert!(String::from_utf8_lossy(&staged.raw_bytes).contains("+line 2 staged"));

    let unstaged = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("sample.txt"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("unstaged diff with color.ui=always");
    assert!(
        !unstaged.raw_bytes.contains(&0x1b),
        "Unstaged raw diff must not contain ANSI escape codes"
    );
    assert!(String::from_utf8_lossy(&unstaged.raw_bytes).contains("+line 3 wt"));
}

#[test]
fn broken_required_filter_degrades_scan_and_diff_without_breaking_healthy_filters() {
    let repo = init_fixture_repo("turret-reader-targeted-filter-recovery");
    let root = repo.path();
    let env_state = EnvFixState::new();

    write_file_rel(
        root,
        ".gitattributes",
        b"*.good filter=goodfilter\n*.broken filter=brokenfilter\n",
    );
    // 先配置正常工作的 goodfilter（把小写转大写后存入对象库）
    assert_git_ok(
        root,
        &["config", "--local", "filter.goodfilter.clean", "tr a-z A-Z"],
    );
    assert_git_ok(
        root,
        &["config", "--local", "filter.goodfilter.smudge", "cat"],
    );
    assert_git_ok(
        root,
        &["config", "--local", "filter.goodfilter.required", "true"],
    );

    write_file_rel(root, "clean.good", b"hello healthy filter\n");
    write_file_rel(root, "target.broken", b"broken v1\n");

    assert_git_ok(
        root,
        &[
            "-c",
            "filter.brokenfilter.clean=cat",
            "-c",
            "filter.brokenfilter.smudge=cat",
            "-c",
            "filter.brokenfilter.process=",
            "-c",
            "filter.brokenfilter.required=false",
            "add",
            ".",
        ],
    );
    assert_git_ok(
        root,
        &["commit", "-m", "baseline with good and broken filters"],
    );

    // 注入必需但故障的 brokenfilter，保持 goodfilter 正常工作
    assert_git_ok(
        root,
        &[
            "config",
            "--local",
            "filter.brokenfilter.clean",
            "nonexistent-turret-broken-clean-99999",
        ],
    );
    assert_git_ok(
        root,
        &[
            "config",
            "--local",
            "filter.brokenfilter.smudge",
            "nonexistent-turret-broken-smudge-99999",
        ],
    );
    assert_git_ok(
        root,
        &["config", "--local", "filter.brokenfilter.required", "true"],
    );

    // 重写 clean.good 相同内容使 stat 过期，强迫 git status/diff 必须重新执行 goodfilter.clean
    std::thread::sleep(Duration::from_millis(20));
    write_file_rel(root, "clean.good", b"hello healthy filter\n");
    write_file_rel(root, "target.broken", b"broken v2\n");

    // 1. scan_repo_snapshot 在故障必需 filter 仓下精准降级成功，且 goodfilter 不被误改
    let scan = block_on(scan_repo_snapshot(
        "repo-filter-degraded",
        root,
        1,
        1,
        &env_state,
        None,
    ))
    .expect("scan_repo_snapshot must succeed with targeted filter degradation");
    assert!(scan.status_filter_degraded);
    assert!(scan.status_degraded_reason.is_some());
    assert!(
        scan.snapshot
            .files
            .iter()
            .any(|e| e.repo_path == "target.broken"
                && e.worktree_status == FileChangeStatus::Modified),
        "target.broken must be reported as modified"
    );
    assert!(
        !scan
            .snapshot
            .files
            .iter()
            .any(|e| e.repo_path == "clean.good"),
        "clean.good must remain clean because healthy goodfilter was NOT overridden"
    );

    // 2. 全仓 Unstaged Diff 仅覆盖 brokenfilter，goodfilter 仍正常工作不产生虚假差异
    let diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        None,
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("whole-repo diff must succeed with targeted filter override");
    assert!(diff.fallback.used_filter_fallback);
    let diff_text = String::from_utf8_lossy(&diff.raw_bytes);
    assert!(diff_text.contains("+broken v2"));
    assert!(
        !diff_text.contains("clean.good") && !diff_text.contains("HELLO HEALTHY FILTER"),
        "healthy goodfilter must NOT be overridden into cat: {diff_text}"
    );
}

#[test]
fn scan_repo_snapshot_covers_real_two_column_statuses_renames_copies_typechange_and_conflicts() {
    let repo = init_fixture_repo("turret-reader-statuses");
    let root = repo.path();
    assert_git_ok(root, &["config", "--local", "diff.renames", "copies"]);
    assert_git_ok(root, &["config", "--local", "status.renames", "copies"]);

    let copy_payload = concat!(
        "unique copy payload line 01\n",
        "unique copy payload line 02\n",
        "unique copy payload line 03\n",
        "unique copy payload line 04\n",
        "unique copy payload line 05\n",
        "unique copy payload line 06\n",
        "unique copy payload line 07\n",
        "unique copy payload line 08\n",
        "unique copy payload line 09\n",
        "unique copy payload line 10\n",
    );

    write_file_rel(root, "keep_partial.txt", b"line1\nline2\n");
    write_file_rel(root, "to_rename.txt", b"unique rename payload 1234567890\n");
    write_file_rel(root, "copy_source.txt", copy_payload.as_bytes());
    write_file_rel(root, "type_target.txt", b"plain regular file content\n");
    write_file_rel(root, "to_delete.txt", b"will delete\n");
    assert_git_ok(root, &["add", "."]);
    assert_git_ok(root, &["commit", "-m", "initial commit"]);

    write_file_rel(root, "keep_partial.txt", b"line1\nstaged\n");
    assert_git_ok(root, &["add", "keep_partial.txt"]);
    write_file_rel(root, "keep_partial.txt", b"line1\nstaged\nunstaged\n");

    assert_git_ok(root, &["mv", "to_rename.txt", "renamed_dest.txt"]);

    write_file_rel(root, "copied_dest.txt", copy_payload.as_bytes());
    write_file_rel(
        root,
        "copy_source.txt",
        format!("{copy_payload}source edited\n").as_bytes(),
    );
    assert_git_ok(root, &["add", "copied_dest.txt", "copy_source.txt"]);

    let blob_oid = assert_git_ok(root, &["rev-parse", "HEAD:type_target.txt"])
        .trim()
        .to_string();
    assert_git_ok(
        root,
        &[
            "update-index",
            "--cacheinfo",
            &format!("120000,{blob_oid},type_target.txt"),
        ],
    );

    fs::remove_file(root.join("to_delete.txt")).expect("remove worktree file");

    write_file_rel(root, "newly_staged.txt", b"staged new\n");
    assert_git_ok(root, &["add", "newly_staged.txt"]);
    write_file_rel(root, "nested/untracked.txt", b"untracked\n");

    let env_state = EnvFixState::new();
    let scan = block_on(scan_repo_snapshot(
        "repo-status-1",
        root,
        7,
        3,
        &env_state,
        None,
    ))
    .expect("scan_repo_snapshot should succeed");

    assert_eq!(scan.snapshot.repo_id, "repo-status-1");
    assert_eq!(scan.snapshot.state_version, 7);
    assert_eq!(scan.snapshot.index_version, 3);
    assert_eq!(scan.snapshot.head_kind, HeadKind::Normal);
    assert!(scan.snapshot.head_oid.is_some());
    assert_eq!(scan.snapshot.operation_kind, RepoOperationKind::None);
    assert_eq!(scan.snapshot.conflict_count, 0);
    assert!(!scan.status_filter_degraded);
    assert_eq!(scan.status_degraded_reason, None);
    assert!(scan.snapshot.allowed_actions.has_staged_changes);
    assert!(scan.snapshot.allowed_actions.can_commit);
    assert!(scan.snapshot.allowed_actions.can_stage);
    assert!(scan.snapshot.allowed_actions.can_unstage);
    assert_eq!(scan.fixed_index_snapshot.index_version, 3);
    assert_eq!(
        scan.fixed_index_snapshot.index_fingerprint,
        scan.index_fingerprint
    );
    assert_eq!(scan.fixed_index_snapshot.files, scan.snapshot.files);
    assert!(!scan.fixed_index_snapshot.entries.is_empty());

    let find = |path: &str| {
        scan.snapshot
            .files
            .iter()
            .find(|e| e.repo_path == path)
            .unwrap_or_else(|| panic!("expected entry '{path}' in {:?}", scan.snapshot.files))
    };

    let partial = find("keep_partial.txt");
    assert_eq!(partial.index_status, FileChangeStatus::Modified);
    assert_eq!(partial.worktree_status, FileChangeStatus::Modified);
    assert!(is_partially_staged(partial));

    let renamed = find("renamed_dest.txt");
    assert_eq!(renamed.index_status, FileChangeStatus::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("to_rename.txt"));

    let copied = find("copied_dest.txt");
    assert_eq!(copied.index_status, FileChangeStatus::Copied);
    assert_eq!(copied.old_path.as_deref(), Some("copy_source.txt"));

    let typed = find("type_target.txt");
    assert_eq!(typed.index_status, FileChangeStatus::TypeChanged);

    let deleted = find("to_delete.txt");
    assert_eq!(deleted.index_status, FileChangeStatus::Unmodified);
    assert_eq!(deleted.worktree_status, FileChangeStatus::Deleted);

    let added = find("newly_staged.txt");
    assert_eq!(added.index_status, FileChangeStatus::Added);
    assert_eq!(added.worktree_status, FileChangeStatus::Unmodified);

    let untracked = find("nested/untracked.txt");
    assert_eq!(untracked.index_status, FileChangeStatus::Untracked);
    assert_eq!(untracked.worktree_status, FileChangeStatus::Untracked);
    assert_eq!(
        untracked.display_path,
        platform::format_display_path("nested/untracked.txt", platform::current_platform())
    );

    let conflict_repo = init_fixture_repo("turret-reader-conflicts");
    let croot = conflict_repo.path();
    write_file_rel(croot, "shared.txt", b"base\n");
    assert_git_ok(croot, &["add", "shared.txt"]);
    assert_git_ok(croot, &["commit", "-m", "base"]);
    let main_branch = assert_git_ok(croot, &["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string();

    assert_git_ok(croot, &["checkout", "-b", "feature"]);
    write_file_rel(croot, "shared.txt", b"feature change\n");
    write_file_rel(croot, "both_added.txt", b"added in feature\n");
    assert_git_ok(croot, &["add", "."]);
    assert_git_ok(croot, &["commit", "-m", "feature commit"]);

    assert_git_ok(croot, &["checkout", &main_branch]);
    write_file_rel(croot, "shared.txt", b"main change\n");
    write_file_rel(croot, "both_added.txt", b"added in main\n");
    assert_git_ok(croot, &["add", "."]);
    assert_git_ok(croot, &["commit", "-m", "main commit"]);

    let merge_out = run_git_fixture(croot, &["merge", "feature"]);
    assert!(!merge_out.status.success(), "merge must produce conflicts");

    let cscan = block_on(scan_repo_snapshot(
        "repo-conflict-1",
        croot,
        2,
        2,
        &env_state,
        None,
    ))
    .expect("scan conflicted repo");
    assert_eq!(cscan.snapshot.operation_kind, RepoOperationKind::Merging);
    assert_eq!(cscan.snapshot.conflict_count, 2);
    assert_eq!(
        cscan.snapshot.conflicted_paths,
        vec!["both_added.txt".to_string(), "shared.txt".to_string()]
    );
    assert!(!cscan.snapshot.allowed_actions.can_commit);
    assert!(cscan.snapshot.allowed_actions.can_abort_operation);
    assert!(!cscan.snapshot.allowed_actions.can_continue_operation);
    for entry in &cscan.snapshot.files {
        assert!(entry.is_conflicted);
        assert_eq!(entry.index_status, FileChangeStatus::Conflicted);
        assert_eq!(entry.worktree_status, FileChangeStatus::Conflicted);
        assert!(!is_partially_staged(entry));
    }
}

#[test]
fn tracked_ignored_file_modifications_are_reported_while_ignored_dirs_produce_no_noise() {
    let repo = init_fixture_repo("turret-reader-gitignore");
    let root = repo.path();

    write_file_rel(root, ".gitignore", b"node_modules/\ntarget/\n*.secret\n");
    write_file_rel(root, "config.secret", b"initial tracked secret\n");
    assert_git_ok(root, &["add", ".gitignore"]);
    assert_git_ok(root, &["add", "-f", "config.secret"]);
    assert_git_ok(root, &["commit", "-m", "track ignored file"]);

    for i in 0..25 {
        write_file_rel(
            root,
            &format!("node_modules/pkg-{i}/index.js"),
            b"module.exports = {};\n",
        );
        write_file_rel(
            root,
            &format!("target/debug/artifact-{i}.o"),
            b"binary-noise",
        );
    }
    write_file_rel(root, "untracked.secret", b"ignored untracked\n");

    write_file_rel(root, "config.secret", b"modified tracked secret\n");

    let env_state = EnvFixState::new();
    let scan = block_on(scan_repo_snapshot(
        "repo-ignore-1",
        root,
        1,
        1,
        &env_state,
        None,
    ))
    .expect("scan repo with ignored files");

    assert_eq!(scan.snapshot.files.len(), 1);
    assert_eq!(scan.snapshot.files[0].repo_path, "config.secret");
    assert_eq!(
        scan.snapshot.files[0].index_status,
        FileChangeStatus::Unmodified
    );
    assert_eq!(
        scan.snapshot.files[0].worktree_status,
        FileChangeStatus::Modified
    );
}

#[test]
fn repeated_readonly_scans_and_diffs_never_mutate_git_index_bytes_or_mtime() {
    let repo = init_fixture_repo("turret-reader-immutable-index");
    let root = repo.path();

    write_file_rel(root, "tracked.txt", b"hello world\n");
    assert_git_ok(root, &["add", "tracked.txt"]);
    assert_git_ok(root, &["commit", "-m", "initial"]);

    // 延迟后覆写相同内容触发 stat 缓存过期（验证 -c diff.autoRefreshIndex=false 与 --no-optional-locks 彻底防刷新）
    std::thread::sleep(Duration::from_millis(25));
    write_file_rel(root, "tracked.txt", b"hello world\n");
    write_file_rel(root, "untracked.txt", b"extra\n");

    let index_path = root.join(".git").join("index");
    let before_bytes = fs::read(&index_path).expect("read index before");
    let before_mtime = fs::metadata(&index_path)
        .expect("stat index before")
        .modified()
        .expect("index mtime before");
    let before_fp = compute_index_fingerprint(&root.join(".git")).expect("fp before");
    assert!(before_fp.exists);
    assert_eq!(before_fp.byte_len, before_bytes.len() as u64);

    let env_state = EnvFixState::new();
    for round in 1..=5_u64 {
        let scan = block_on(scan_repo_snapshot(
            "repo-ro-1",
            root,
            round,
            1,
            &env_state,
            None,
        ))
        .expect("readonly scan succeeds");
        assert_eq!(scan.index_fingerprint, before_fp);

        let _staged = block_on(read_raw_diff(
            root,
            RawDiffBasis::Staged,
            None,
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("readonly staged diff succeeds");

        let _unstaged_all = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            None,
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("readonly unstaged diff succeeds");

        let _unstaged_tracked = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("tracked.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("readonly single-path unstaged diff succeeds");
    }

    let after_bytes = fs::read(&index_path).expect("read index after");
    let after_mtime = fs::metadata(&index_path)
        .expect("stat index after")
        .modified()
        .expect("index mtime after");
    let after_fp = compute_index_fingerprint(&root.join(".git")).expect("fp after");

    assert_eq!(
        after_bytes, before_bytes,
        ".git/index bytes must not change"
    );
    assert_eq!(
        after_mtime, before_mtime,
        ".git/index mtime must not change"
    );
    assert_eq!(
        after_fp, before_fp,
        "IndexFingerprint must remain identical"
    );
}

#[test]
fn fixed_index_snapshot_and_index_fingerprint_detect_absent_and_mutations() {
    let repo = init_fixture_repo("turret-reader-fingerprint");
    let root = repo.path();
    let git_dir = root.join(".git");

    let absent_fp = compute_index_fingerprint(&git_dir).expect("compute absent fingerprint");
    assert!(!absent_fp.exists);
    assert_eq!(absent_fp.byte_len, 0);
    assert_eq!(absent_fp.modified_nanos, None);
    assert_eq!(absent_fp.content_hash, "absent");

    let env_state = EnvFixState::new();
    let scan_unborn_empty = block_on(scan_repo_snapshot(
        "repo-fp-1",
        root,
        1,
        1,
        &env_state,
        None,
    ))
    .expect("scan empty unborn repo");
    assert_eq!(scan_unborn_empty.snapshot.head_kind, HeadKind::Unborn);
    assert_eq!(scan_unborn_empty.index_fingerprint, absent_fp);
    assert_eq!(
        scan_unborn_empty.fixed_index_snapshot.head_kind,
        HeadKind::Unborn
    );
    assert_eq!(scan_unborn_empty.fixed_index_snapshot.head_oid, None);
    assert_eq!(
        scan_unborn_empty.fixed_index_snapshot.index_fingerprint,
        absent_fp
    );
    assert!(scan_unborn_empty.fixed_index_snapshot.entries.is_empty());

    write_file_rel(root, "a.txt", b"alpha\n");
    assert_git_ok(root, &["add", "a.txt"]);
    let scan_staged_1 = block_on(scan_repo_snapshot(
        "repo-fp-1",
        root,
        2,
        2,
        &env_state,
        None,
    ))
    .expect("scan after first stage");
    assert!(scan_staged_1.index_fingerprint.exists);
    assert!(scan_staged_1.index_fingerprint.byte_len > 0);
    assert_eq!(scan_staged_1.index_fingerprint.content_hash.len(), 64);
    assert_ne!(scan_staged_1.index_fingerprint, absent_fp);
    assert_eq!(scan_staged_1.fixed_index_snapshot.index_version, 2);
    assert_eq!(scan_staged_1.fixed_index_snapshot.files.len(), 1);
    assert_eq!(scan_staged_1.fixed_index_snapshot.entries.len(), 1);

    // `content_equals` 仅比较存在性、长度与内容哈希，忽略 mtime 差异
    let mut same_content_diff_mtime = scan_staged_1.index_fingerprint.clone();
    same_content_diff_mtime.modified_nanos = Some(123_456_789);
    assert!(scan_staged_1
        .index_fingerprint
        .content_equals(&same_content_diff_mtime));

    write_file_rel(root, "b.txt", b"beta\n");
    assert_git_ok(root, &["add", "b.txt"]);
    let scan_staged_2 = block_on(scan_repo_snapshot(
        "repo-fp-1",
        root,
        3,
        3,
        &env_state,
        None,
    ))
    .expect("scan after second stage");
    assert_ne!(
        scan_staged_2.index_fingerprint.content_hash,
        scan_staged_1.index_fingerprint.content_hash
    );
    assert!(!scan_staged_2
        .index_fingerprint
        .content_equals(&scan_staged_1.index_fingerprint));
    assert_ne!(
        scan_staged_2.fixed_index_snapshot.snapshot_id,
        scan_staged_1.fixed_index_snapshot.snapshot_id
    );
    assert_eq!(scan_staged_2.fixed_index_snapshot.files.len(), 2);
    assert_eq!(scan_staged_2.fixed_index_snapshot.entries.len(), 2);
}

#[test]
fn read_raw_diff_supports_unborn_staged_normal_staged_and_unstaged_and_cancellation() {
    let repo = init_fixture_repo("turret-reader-raw-diff");
    let root = repo.path();
    let env_state = EnvFixState::new();

    let empty_unborn_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Staged,
        None,
        HeadKind::Unborn,
        &env_state,
        None,
    ))
    .expect("empty unborn staged diff must succeed");
    assert!(empty_unborn_diff.raw_bytes.is_empty());

    write_file_rel(root, "first.txt", b"first commit line\n");
    assert_git_ok(root, &["add", "first.txt"]);

    let unborn_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Staged,
        Some("first.txt"),
        HeadKind::Unborn,
        &env_state,
        None,
    ))
    .expect("unborn staged diff must succeed");
    assert_eq!(unborn_diff.basis, RawDiffBasis::Staged);
    assert_eq!(unborn_diff.repo_path.as_deref(), Some("first.txt"));
    assert!(!unborn_diff.fallback.used_filter_fallback);
    assert!(!unborn_diff.fallback.detected_lfs_pointer);
    let unborn_text = String::from_utf8_lossy(&unborn_diff.raw_bytes);
    assert!(unborn_text.contains("+first commit line"));

    assert_git_ok(root, &["commit", "-m", "initial"]);
    write_file_rel(root, "first.txt", b"first commit line\nstaged line\n");
    assert_git_ok(root, &["add", "first.txt"]);
    write_file_rel(
        root,
        "first.txt",
        b"first commit line\nstaged line\nunstaged line\n",
    );

    let staged_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Staged,
        Some("first.txt"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("normal staged diff");
    let staged_text = String::from_utf8_lossy(&staged_diff.raw_bytes);
    assert!(staged_text.contains("+staged line"));
    assert!(!staged_text.contains("+unstaged line"));

    let unstaged_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("first.txt"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("normal unstaged diff");
    let unstaged_text = String::from_utf8_lossy(&unstaged_diff.raw_bytes);
    assert!(unstaged_text.contains("+unstaged line"));
    assert!(!unstaged_text.contains("+staged line"));

    let token = CancellationToken::new();
    token.cancel();
    let cancel_err = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("first.txt"),
        HeadKind::Normal,
        &env_state,
        Some(&token),
    ))
    .expect_err("cancelled raw diff must fail with Cancelled");
    assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
}

#[test]
fn read_raw_diff_detects_lfs_pointer_and_falls_back_on_broken_filters_without_mutating_repo() {
    let repo = init_fixture_repo("turret-reader-lfs-filter");
    let root = repo.path();
    let env_state = EnvFixState::new();

    let lfs_pointer_v1 = b"version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n";
    let lfs_pointer_v2 = b"version https://git-lfs.github.com/spec/v1\noid sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nsize 67890\n";

    write_file_rel(
        root,
        ".gitattributes",
        b"*.bin filter=lfs diff=lfs merge=lfs -text\n*.secret filter=brokenfilter\n",
    );
    write_file_rel(root, "asset.bin", lfs_pointer_v1);
    write_file_rel(root, "vault.secret", b"secret v1\n");

    assert_git_ok(
        root,
        &[
            "-c",
            "filter.lfs.clean=cat",
            "-c",
            "filter.lfs.smudge=cat",
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.required=false",
            "-c",
            "filter.brokenfilter.clean=cat",
            "-c",
            "filter.brokenfilter.smudge=cat",
            "-c",
            "filter.brokenfilter.process=",
            "-c",
            "filter.brokenfilter.required=false",
            "add",
            ".",
        ],
    );
    assert_git_ok(root, &["commit", "-m", "baseline with attributes"]);

    assert_git_ok(
        root,
        &[
            "config",
            "--local",
            "filter.lfs.clean",
            "nonexistent-turret-lfs-clean-99999",
        ],
    );
    assert_git_ok(
        root,
        &[
            "config",
            "--local",
            "filter.lfs.smudge",
            "nonexistent-turret-lfs-smudge-99999",
        ],
    );
    assert_git_ok(
        root,
        &[
            "config",
            "--local",
            "filter.lfs.process",
            "nonexistent-turret-lfs-process-99999",
        ],
    );
    assert_git_ok(root, &["config", "--local", "filter.lfs.required", "true"]);

    assert_git_ok(
        root,
        &[
            "config",
            "--local",
            "filter.brokenfilter.clean",
            "nonexistent-turret-broken-clean-99999",
        ],
    );
    assert_git_ok(
        root,
        &[
            "config",
            "--local",
            "filter.brokenfilter.smudge",
            "nonexistent-turret-broken-smudge-99999",
        ],
    );
    assert_git_ok(
        root,
        &["config", "--local", "filter.brokenfilter.required", "true"],
    );

    write_file_rel(root, "asset.bin", lfs_pointer_v2);
    write_file_rel(root, "vault.secret", b"secret v2\n");

    let index_path = root.join(".git").join("index");
    let index_bytes_before = fs::read(&index_path).expect("read index before");
    let index_mtime_before = fs::metadata(&index_path)
        .expect("stat index before")
        .modified()
        .expect("index mtime before");
    let asset_bytes_before = fs::read(root.join("asset.bin")).expect("read asset before");
    let secret_bytes_before = fs::read(root.join("vault.secret")).expect("read secret before");

    let lfs_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("asset.bin"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("LFS raw diff should succeed via readonly filter fallback");
    assert!(lfs_diff.fallback.used_filter_fallback);
    assert!(lfs_diff.fallback.detected_lfs_pointer);
    assert_eq!(
        lfs_diff.fallback.detected_attributes_filters,
        vec!["lfs".to_string()]
    );
    assert!(lfs_diff.fallback.reason.is_some());
    let lfs_text = String::from_utf8_lossy(&lfs_diff.raw_bytes);
    assert!(lfs_text.contains("size 67890"));

    let secret_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        Some("vault.secret"),
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("broken custom filter raw diff should succeed via readonly fallback");
    assert!(secret_diff.fallback.used_filter_fallback);
    assert!(!secret_diff.fallback.detected_lfs_pointer);
    assert_eq!(
        secret_diff.fallback.detected_attributes_filters,
        vec!["brokenfilter".to_string()]
    );
    assert!(secret_diff.fallback.reason.is_some());
    let secret_text = String::from_utf8_lossy(&secret_diff.raw_bytes);
    assert!(secret_text.contains("+secret v2"));

    let all_diff = block_on(read_raw_diff(
        root,
        RawDiffBasis::Unstaged,
        None,
        HeadKind::Normal,
        &env_state,
        None,
    ))
    .expect("whole-repo diff with broken filters should succeed via readonly fallback");
    assert!(all_diff.fallback.used_filter_fallback);
    assert!(all_diff.fallback.detected_lfs_pointer);
    assert!(all_diff
        .fallback
        .detected_attributes_filters
        .contains(&"lfs".to_string()));
    assert!(all_diff
        .fallback
        .detected_attributes_filters
        .contains(&"brokenfilter".to_string()));

    assert_eq!(
        fs::read(&index_path).expect("read index after"),
        index_bytes_before
    );
    assert_eq!(
        fs::metadata(&index_path)
            .expect("stat index after")
            .modified()
            .expect("index mtime after"),
        index_mtime_before
    );
    assert_eq!(
        fs::read(root.join("asset.bin")).expect("read asset after"),
        asset_bytes_before
    );
    assert_eq!(
        fs::read(root.join("vault.secret")).expect("read secret after"),
        secret_bytes_before
    );
}

// ========================================================================
// 10D.1 单元测试：双基准 Unified Diff、忽略空白、二进制、元数据与三维阈值分块
// ========================================================================

fn make_diff_request(
    snapshot: &RepoSnapshot,
    repo_path: &str,
    basis: DiffBasis,
    ignore_whitespace: bool,
) -> DiffRequest {
    DiffRequest {
        repo_id: snapshot.repo_id.clone(),
        repo_path: repo_path.to_string(),
        basis,
        ignore_whitespace,
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        request_id: Some("req-10d1-test".to_string()),
        hunk_index: None,
        chunk_index: None,
        commit_oid: None,
        parent_oid: None,
    }
}

#[test]
fn file_diff_dual_basis_abc_unborn_untracked_and_ignore_whitespace_are_readonly() {
    use crate::repo_manager::RepoManager;

    let repo = init_fixture_repo("turret-reader-10d1-dual-basis");
    let root = repo.path();
    let git_dir = root.join(".git");
    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());

    // 1. Unborn HEAD：暂存首文件应相对空树产出 Staged 新增差异，且未跟踪文件只读不写 Index
    write_file_rel(root, "first.txt", b"unborn line 1\n\tindented line 2\n");
    assert_git_ok(root, &["add", "first.txt"]);
    write_file_rel(root, "untracked.txt", b"  leading spaces\nsecond line");

    let (handle, snap_unborn) =
        block_on(manager.open_repo_handle(root, None)).expect("open unborn repo");
    assert_eq!(snap_unborn.head_kind, HeadKind::Unborn);
    let fp_unborn_before = compute_index_fingerprint(&git_dir).expect("fp before unborn diff");

    let unborn_staged = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap_unborn, "first.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("unborn staged diff");
    assert_eq!(unborn_staged.kind, DiffKind::Text);
    assert_eq!(unborn_staged.hunk_count, 1);
    assert_eq!(unborn_staged.lines.len(), 2);
    assert_eq!(unborn_staged.lines[0].kind, DiffLineKind::Addition);
    assert_eq!(unborn_staged.lines[0].hunk_id, "hunk-0");
    assert_eq!(unborn_staged.lines[0].old_line_number, None);
    assert_eq!(unborn_staged.lines[0].new_line_number, Some(1));
    assert_eq!(unborn_staged.lines[0].content, "unborn line 1");
    assert_eq!(unborn_staged.lines[1].content, "\tindented line 2");
    assert_eq!(unborn_staged.old_mode, None);
    assert_eq!(unborn_staged.new_mode.as_deref(), Some("100644"));

    // 未跟踪文件在 Unstaged 下生成虚拟新增行且含 NoNewline，同时不改动 Index
    let untracked_diff = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap_unborn, "untracked.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("untracked unstaged diff");
    assert_eq!(untracked_diff.kind, DiffKind::Text);
    assert_eq!(untracked_diff.lines.len(), 3);
    assert_eq!(untracked_diff.lines[0].content, "  leading spaces");
    assert_eq!(untracked_diff.lines[1].content, "second line");
    assert_eq!(untracked_diff.lines[2].kind, DiffLineKind::NoNewline);
    assert_eq!(untracked_diff.lines[2].old_line_number, None);
    assert_eq!(untracked_diff.lines[2].new_line_number, None);

    let untracked_staged = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap_unborn, "untracked.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("untracked staged diff should be empty");
    assert_eq!(untracked_staged.kind, DiffKind::Text);
    assert_eq!(untracked_staged.total_lines, 0);
    assert!(untracked_staged.lines.is_empty());

    assert_eq!(
        compute_index_fingerprint(&git_dir).expect("fp after unborn diff"),
        fp_unborn_before,
        "readonly diffs must never mutate .git/index"
    );

    // 2. a07 核心场景：HEAD=A，Index=B，Worktree=C（先提交空白基线，再暂存 abc.txt 避免被一并提交）
    write_file_rel(root, "ws.txt", b"let value = 1;\n");
    assert_git_ok(root, &["add", "ws.txt"]);
    assert_git_ok(root, &["commit", "-m", "commit ws baseline"]);
    write_file_rel(root, "ws.txt", b"let    value   =   1;\n");

    write_file_rel(root, "abc.txt", b"A\n");
    assert_git_ok(root, &["add", "abc.txt"]);
    assert_git_ok(root, &["commit", "-m", "commit A"]);
    write_file_rel(root, "abc.txt", b"B\n");
    assert_git_ok(root, &["add", "abc.txt"]);
    write_file_rel(root, "abc.txt", b"C\n");

    let snap_abc = block_on(handle.refresh_snapshot(None)).expect("refresh snapshot");
    let fp_before = compute_index_fingerprint(&git_dir).expect("fp before abc diff");

    let staged_abc = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap_abc, "abc.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("staged abc diff");
    assert_eq!(staged_abc.kind, DiffKind::Text);
    assert_eq!(staged_abc.lines.len(), 2);
    assert_eq!(staged_abc.lines[0].kind, DiffLineKind::Deletion);
    assert_eq!(staged_abc.lines[0].old_line_number, Some(1));
    assert_eq!(staged_abc.lines[0].new_line_number, None);
    assert_eq!(staged_abc.lines[0].content, "A");
    assert_eq!(staged_abc.lines[1].kind, DiffLineKind::Addition);
    assert_eq!(staged_abc.lines[1].old_line_number, None);
    assert_eq!(staged_abc.lines[1].new_line_number, Some(1));
    assert_eq!(staged_abc.lines[1].content, "B");
    assert!(!staged_abc.lines.iter().any(|l| l.content == "C"));

    let unstaged_abc = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap_abc, "abc.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("unstaged abc diff");
    assert_eq!(unstaged_abc.kind, DiffKind::Text);
    assert_eq!(unstaged_abc.lines.len(), 2);
    assert_eq!(unstaged_abc.lines[0].kind, DiffLineKind::Deletion);
    assert_eq!(unstaged_abc.lines[0].content, "B");
    assert_eq!(unstaged_abc.lines[1].kind, DiffLineKind::Addition);
    assert_eq!(unstaged_abc.lines[1].content, "C");
    assert!(!unstaged_abc.lines.iter().any(|l| l.content == "A"));
    assert_ne!(
        staged_abc.source_fingerprint,
        unstaged_abc.source_fingerprint
    );

    // 3. 忽略空白开关切换
    let ws_raw = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap_abc, "ws.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("whitespace diff without -w");
    assert_eq!(ws_raw.hunk_count, 1);
    assert_eq!(ws_raw.total_lines, 2);
    assert!(!ws_raw.ignore_whitespace);

    let ws_ignored = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap_abc, "ws.txt", DiffBasis::Unstaged, true),
        &env_state,
    ))
    .expect("whitespace diff with -w");
    assert_eq!(ws_ignored.hunk_count, 0);
    assert_eq!(ws_ignored.total_lines, 0);
    assert!(ws_ignored.lines.is_empty());
    assert!(ws_ignored.ignore_whitespace);
    assert_ne!(ws_raw.source_fingerprint, ws_ignored.source_fingerprint);

    assert_eq!(
        compute_index_fingerprint(&git_dir).expect("fp after abc diff"),
        fp_before
    );
}

#[test]
fn file_diff_rejects_stale_state_invalid_inputs_and_commit_basis() {
    use crate::repo_manager::RepoManager;

    let repo = init_fixture_repo("turret-reader-10d1-guards");
    let root = repo.path();
    write_file_rel(root, "doc.txt", b"v1\n");
    assert_git_ok(root, &["add", "doc.txt"]);
    assert_git_ok(root, &["commit", "-m", "init"]);
    write_file_rel(root, "doc.txt", b"v2\n");

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap1) = block_on(manager.open_repo_handle(root, None)).expect("open guard repo");

    // Commit 基准已于 11A.2 实装：缺少 commit_oid 时必须返回 InvalidInput
    let commit_err = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap1, "doc.txt", DiffBasis::Commit, false),
        &env_state,
    ))
    .expect_err("Commit basis without commit_oid must return InvalidInput");
    assert_eq!(commit_err.code, AppErrorCode::InvalidInput);

    // repo_id 不一致返回 InvalidInput
    let mut wrong_repo_req = make_diff_request(&snap1, "doc.txt", DiffBasis::Unstaged, false);
    wrong_repo_req.repo_id = "repo-other".to_string();
    assert_eq!(
        block_on(read_file_diff_with_env(&handle, wrong_repo_req, &env_state))
            .expect_err("mismatched repo_id")
            .code,
        AppErrorCode::InvalidInput
    );

    // 空路径、路径穿越、绝对路径返回 InvalidInput
    for bad_path in ["", "../outside.txt", "a/../b.txt", "/etc/passwd", "C:\\x"] {
        let err = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap1, bad_path, DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect_err("unsafe path must fail");
        assert_eq!(
            err.code,
            AppErrorCode::InvalidInput,
            "path '{bad_path}' should be rejected as InvalidInput"
        );
    }

    // 旧 state_version 或旧 index_version 返回 StaleState 并携带最新版本号
    let mut stale_state_req = make_diff_request(&snap1, "doc.txt", DiffBasis::Unstaged, false);
    stale_state_req.state_version = snap1.state_version.saturating_add(99);
    let stale_state_err = block_on(read_file_diff_with_env(
        &handle,
        stale_state_req,
        &env_state,
    ))
    .expect_err("mismatched state_version must fail");
    assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
    assert_eq!(
        stale_state_err.latest_state_version,
        Some(snap1.state_version)
    );
    assert_eq!(
        stale_state_err.latest_index_version,
        Some(snap1.index_version)
    );

    // 外部推进 Index 与版本后，沿用旧快照版本号请求必须返回 StaleState
    assert_git_ok(root, &["add", "doc.txt"]);
    let snap2 = block_on(handle.refresh_snapshot(None)).expect("refresh after stage");
    assert!(snap2.state_version > snap1.state_version);
    assert!(snap2.index_version > snap1.index_version);

    let stale_after_stage = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap1, "doc.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect_err("old snapshot version must be rejected after refresh");
    assert_eq!(stale_after_stage.code, AppErrorCode::StaleState);
    assert_eq!(
        stale_after_stage.latest_state_version,
        Some(snap2.state_version)
    );
    assert_eq!(
        stale_after_stage.latest_index_version,
        Some(snap2.index_version)
    );

    // 验证默认包装入口 `read_file_diff` 使用共享环境也可正常工作
    let ok_via_default = block_on(read_file_diff(
        &handle,
        make_diff_request(&snap2, "doc.txt", DiffBasis::Staged, false),
    ))
    .expect("read_file_diff default wrapper should succeed");
    assert_eq!(ok_via_default.kind, DiffKind::Text);
    assert_eq!(ok_via_default.state_version, snap2.state_version);
    assert_eq!(ok_via_default.index_version, snap2.index_version);
}

#[test]
fn file_diff_detects_binary_mode_only_and_rename_only() {
    use crate::repo_manager::RepoManager;

    let repo = init_fixture_repo("turret-reader-10d1-kinds");
    let root = repo.path();
    write_file_rel(
        root,
        "blob.bin",
        &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x01, 0x02],
    );
    write_file_rel(root, "script.sh", b"#!/bin/sh\necho hi\n");
    write_file_rel(root, "old_name.txt", b"unchanged content\n");
    assert_git_ok(root, &["add", "."]);
    assert_git_ok(root, &["commit", "-m", "baseline"]);

    // 1. 已跟踪二进制修改 + 未跟踪二进制文件
    write_file_rel(
        root,
        "blob.bin",
        &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x09, 0x0a, 0x0b],
    );
    write_file_rel(root, "new_raw.bin", &[0x01, 0x02, 0x00, 0x03, 0x04]);
    // 2. 纯 Mode 变更（跨平台统一通过 Index 权限位构造）
    assert_git_ok(root, &["update-index", "--chmod=+x", "script.sh"]);
    // 3. 纯重命名
    assert_git_ok(root, &["mv", "old_name.txt", "new_name.txt"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open kinds repo");

    let tracked_bin = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "blob.bin", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("tracked binary diff");
    assert_eq!(tracked_bin.kind, DiffKind::Binary);
    assert!(tracked_bin.summary_only);
    assert!(tracked_bin.lines.is_empty());
    assert!(tracked_bin.chunks.is_empty());
    assert_eq!(tracked_bin.hunk_count, 0);
    assert_eq!(tracked_bin.total_chunks, 0);
    let tracked_summary = tracked_bin
        .content_text
        .as_deref()
        .expect("binary summary text");
    assert!(tracked_summary.contains("blob.bin"));
    assert!(tracked_summary.contains("8 bytes"));

    // 二进制文件请求指定 hunk_index 越界返回 InvalidInput
    let mut bin_hunk_req = make_diff_request(&snap, "blob.bin", DiffBasis::Unstaged, false);
    bin_hunk_req.hunk_index = Some(0);
    assert_eq!(
        block_on(read_file_diff_with_env(&handle, bin_hunk_req, &env_state))
            .expect_err("binary hunk_index must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let untracked_bin = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "new_raw.bin", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("untracked binary diff");
    assert_eq!(untracked_bin.kind, DiffKind::Binary);
    assert!(untracked_bin.summary_only);
    assert_eq!(untracked_bin.total_bytes, 5);
    assert!(untracked_bin
        .content_text
        .as_deref()
        .is_some_and(|s| s.contains("new_raw.bin") && s.contains("5 bytes")));

    // 验证解析器同样识别 GIT binary patch
    let git_bin_patch =
        b"diff --git a/p.bin b/p.bin\nindex 1111111..2222222 100644\nGIT binary patch\nliteral 4\nLcmZQzU|<0R002M$\n";
    let parsed_bin_patch = parse_single_file_unified_diff(git_bin_patch, "p.bin", false);
    assert_eq!(parsed_bin_patch.kind, DiffKind::Binary);
    assert!(parsed_bin_patch.hunks.is_empty());

    // 纯 Mode 变更
    let mode_only = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "script.sh", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("mode only diff");
    assert_eq!(mode_only.kind, DiffKind::ModeOnly);
    assert_eq!(mode_only.old_mode.as_deref(), Some("100644"));
    assert_eq!(mode_only.new_mode.as_deref(), Some("100755"));
    assert_eq!(mode_only.hunk_count, 0);
    assert!(mode_only.lines.is_empty());

    // 纯重命名
    let rename_only = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "new_name.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("rename only diff");
    assert_eq!(rename_only.kind, DiffKind::RenameOnly);
    assert_eq!(rename_only.old_path.as_deref(), Some("old_name.txt"));
    assert_eq!(rename_only.new_path.as_deref(), Some("new_name.txt"));
    assert_eq!(rename_only.hunk_count, 0);
    assert!(rename_only.lines.is_empty());
}

#[test]
fn file_diff_thresholds_cover_below_exact_over_and_all_three_reasons() {
    use std::fmt::Write as _;

    use crate::repo_manager::RepoManager;
    use crate::thresholds::{MAX_DIFF_BYTES, MAX_DIFF_LINES, MAX_DIFF_LINE_CHARS};

    let repo = init_fixture_repo("turret-reader-10d1-thresholds");
    let root = repo.path();

    // 1. 行数维度：2999 / 3000 / 3001
    let mk_lines = |count: usize| -> Vec<u8> {
        let mut buf = String::with_capacity(count * 8);
        for i in 0..count {
            let _ = writeln!(buf, "l{i}");
        }
        buf.into_bytes()
    };
    write_file_rel(root, "lines_below.txt", &mk_lines(MAX_DIFF_LINES - 1));
    write_file_rel(root, "lines_exact.txt", &mk_lines(MAX_DIFF_LINES));
    write_file_rel(root, "lines_over.txt", &mk_lines(MAX_DIFF_LINES + 1));

    // 2. 总字节维度（每行 <= 1024 字节，共 512 行，严格控制总行内容字节数）：524287 / 524288 / 524289
    let mk_exact_bytes = |target_bytes: usize| -> Vec<u8> {
        let full_lines = target_bytes / 1024;
        let rem = target_bytes % 1024;
        let mut out = Vec::with_capacity(target_bytes + full_lines + 2);
        let row = [b'b'; 1024];
        for _ in 0..full_lines {
            out.extend_from_slice(&row);
            out.push(b'\n');
        }
        if rem > 0 {
            out.extend(std::iter::repeat_n(b'b', rem));
            out.push(b'\n');
        }
        out
    };
    write_file_rel(root, "bytes_below.txt", &mk_exact_bytes(MAX_DIFF_BYTES - 1));
    write_file_rel(root, "bytes_exact.txt", &mk_exact_bytes(MAX_DIFF_BYTES));
    write_file_rel(root, "bytes_over.txt", &mk_exact_bytes(MAX_DIFF_BYTES + 1));

    // 3. 单行字符数维度（含多字节 Unicode 标量值 `🚀`）：1999 / 2000 / 2001
    let mk_unicode_line = |chars: usize| -> Vec<u8> {
        let mut s = String::with_capacity(chars + 8);
        s.push('🚀');
        for _ in 1..chars {
            s.push('x');
        }
        s.push('\n');
        s.into_bytes()
    };
    write_file_rel(
        root,
        "chars_below.txt",
        &mk_unicode_line(MAX_DIFF_LINE_CHARS - 1),
    );
    write_file_rel(
        root,
        "chars_exact.txt",
        &mk_unicode_line(MAX_DIFF_LINE_CHARS),
    );
    write_file_rel(
        root,
        "chars_over.txt",
        &mk_unicode_line(MAX_DIFF_LINE_CHARS + 1),
    );

    // 4. 三维度同时超限
    let mut all_over = String::with_capacity(MAX_DIFF_BYTES + 4096);
    for _ in 0..(MAX_DIFF_LINE_CHARS + 5) {
        all_over.push('z');
    }
    all_over.push('\n');
    let pad_line = "p".repeat(200);
    for _ in 0..MAX_DIFF_LINES {
        all_over.push_str(&pad_line);
        all_over.push('\n');
    }
    write_file_rel(root, "all_over.txt", all_over.as_bytes());

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) =
        block_on(manager.open_repo_handle(root, None)).expect("open threshold repo");

    let read = |path: &str| {
        block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, path, DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("read threshold file diff")
    };

    let lb = read("lines_below.txt");
    assert!(!lb.summary_only);
    assert!(lb.truncated_reasons.is_empty());
    assert_eq!(lb.total_lines, MAX_DIFF_LINES - 1);
    assert_eq!(lb.lines.len(), MAX_DIFF_LINES - 1);

    let le = read("lines_exact.txt");
    assert!(!le.summary_only);
    assert!(le.truncated_reasons.is_empty());
    assert_eq!(le.total_lines, MAX_DIFF_LINES);
    assert_eq!(le.lines.len(), MAX_DIFF_LINES);

    let lo = read("lines_over.txt");
    assert!(lo.summary_only);
    assert_eq!(lo.truncated_reasons, vec![DiffTruncatedReason::MaxLines]);
    assert_eq!(lo.total_lines, MAX_DIFF_LINES + 1);
    assert!(lo.lines.is_empty());
    assert_eq!(lo.total_chunks, 7);

    let bb = read("bytes_below.txt");
    assert!(!bb.summary_only);
    assert_eq!(bb.total_bytes, MAX_DIFF_BYTES - 1);

    let be = read("bytes_exact.txt");
    assert!(!be.summary_only);
    assert_eq!(be.total_bytes, MAX_DIFF_BYTES);

    let bo = read("bytes_over.txt");
    assert!(bo.summary_only);
    assert_eq!(bo.truncated_reasons, vec![DiffTruncatedReason::MaxBytes]);
    assert_eq!(bo.total_bytes, MAX_DIFF_BYTES + 1);
    assert!(bo.lines.is_empty());

    let cb = read("chars_below.txt");
    assert!(!cb.summary_only);
    assert_eq!(cb.max_line_chars, MAX_DIFF_LINE_CHARS - 1);

    let ce = read("chars_exact.txt");
    assert!(!ce.summary_only);
    assert_eq!(ce.max_line_chars, MAX_DIFF_LINE_CHARS);

    let co = read("chars_over.txt");
    assert!(co.summary_only);
    assert_eq!(
        co.truncated_reasons,
        vec![DiffTruncatedReason::MaxLineChars]
    );
    assert_eq!(co.max_line_chars, MAX_DIFF_LINE_CHARS + 1);
    assert!(co.lines.is_empty());

    let ao = read("all_over.txt");
    assert!(ao.summary_only);
    assert_eq!(
        ao.truncated_reasons,
        vec![
            DiffTruncatedReason::MaxLines,
            DiffTruncatedReason::MaxBytes,
            DiffTruncatedReason::MaxLineChars,
        ]
    );
    assert!(ao.lines.is_empty());
}

#[test]
fn file_diff_chunk_slicing_reassembles_100_percent_including_oversized_single_line() {
    use std::fmt::Write as _;

    use crate::repo_manager::RepoManager;
    use crate::thresholds::{DIFF_CHUNK_MAX_BYTES, DIFF_CHUNK_MAX_LINES, MAX_DIFF_LINES};

    let repo = init_fixture_repo("turret-reader-10d1-chunks");
    let root = repo.path();

    // 构造超过总行数阈值的多行文件，验证跨 7 个分片的完整拼接还原
    let total_expected = MAX_DIFF_LINES + 25;
    let mut expected_contents: Vec<String> = Vec::with_capacity(total_expected);
    let mut big_buf = String::with_capacity(total_expected * 16);
    for i in 0..total_expected {
        let row = format!("row-{i:04}-payload");
        big_buf.push_str(&row);
        big_buf.push('\n');
        expected_contents.push(row);
    }
    write_file_rel(root, "many_lines.txt", big_buf.as_bytes());

    // 构造单行超过 128 KiB（DIFF_CHUNK_MAX_BYTES）且前后有普通行的文件，验证单行推进无死循环且拼接 100% 完整
    let giant_line = "G".repeat(DIFF_CHUNK_MAX_BYTES + 256);
    let giant_expected = [
        "prefix-line".to_string(),
        giant_line.clone(),
        "suffix-line".to_string(),
    ];
    let giant_text = format!("prefix-line\n{giant_line}\nsuffix-line\n");
    write_file_rel(root, "giant_single_line.txt", giant_text.as_bytes());

    // 构造小型多 Hunk 文件，验证非摘要模式同样支持按 hunk_index 精确切片与越界拒绝
    let mut base_multi = String::new();
    for i in 1..=20 {
        let _ = writeln!(base_multi, "base-{i}");
    }
    write_file_rel(root, "multi_hunk.txt", base_multi.as_bytes());
    assert_git_ok(root, &["add", "multi_hunk.txt"]);
    assert_git_ok(root, &["commit", "-m", "base multi hunk"]);
    let modified_multi = base_multi
        .replace("base-2\n", "changed-2\n")
        .replace("base-19\n", "changed-19\n");
    write_file_rel(root, "multi_hunk.txt", modified_multi.as_bytes());

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open chunk repo");

    // A. 超大行数文件按 chunks 目录逐片拉取并 100% 还原
    let summary = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "many_lines.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("many_lines summary");
    assert!(summary.summary_only);
    assert!(summary.lines.is_empty());
    assert_eq!(summary.hunk_count, 1);
    assert_eq!(summary.total_lines, total_expected);
    assert_eq!(summary.chunks.len(), summary.total_chunks as usize);
    assert!(summary.chunks.len() > 1);
    assert_eq!(summary.chunks[0].line_count, DIFF_CHUNK_MAX_LINES);

    let mut reassembled: Vec<DiffLine> = Vec::with_capacity(total_expected);
    let mut running_lines = 0usize;
    let mut running_bytes = 0usize;
    for slice in &summary.chunks {
        assert_eq!(slice.offset_lines, running_lines);
        assert_eq!(slice.offset_bytes, running_bytes);

        let mut req = make_diff_request(&snap, "many_lines.txt", DiffBasis::Unstaged, false);
        req.hunk_index = Some(slice.hunk_index);
        req.chunk_index = Some(slice.chunk_index);
        let part =
            block_on(read_file_diff_with_env(&handle, req, &env_state)).expect("fetch chunk slice");
        assert!(!part.summary_only);
        assert_eq!(part.source_fingerprint, summary.source_fingerprint);
        assert_eq!(part.chunk_index, slice.chunk_index);
        assert_eq!(part.total_chunks, slice.total_chunks);
        assert_eq!(part.offset_lines, slice.offset_lines);
        assert_eq!(part.offset_bytes, slice.offset_bytes);
        assert_eq!(part.lines.len(), slice.line_count);
        assert_eq!(part.chunks, summary.chunks);

        let part_bytes: usize = part.lines.iter().map(|l| l.content.len()).sum();
        assert_eq!(part_bytes, slice.byte_size);
        running_lines += slice.line_count;
        running_bytes += slice.byte_size;
        reassembled.extend(part.lines);
    }

    assert_eq!(running_lines, summary.total_lines);
    assert_eq!(running_bytes, summary.total_bytes);
    let reassembled_contents: Vec<String> = reassembled.iter().map(|l| l.content.clone()).collect();
    assert_eq!(reassembled_contents, expected_contents);
    for (idx, line) in reassembled.iter().enumerate() {
        assert_eq!(line.kind, DiffLineKind::Addition);
        assert_eq!(line.hunk_id, "hunk-0");
        assert_eq!(line.new_line_number, Some((idx + 1) as u32));
    }

    // 越界 hunk_index / chunk_index 均返回 InvalidInput
    let mut bad_hunk = make_diff_request(&snap, "many_lines.txt", DiffBasis::Unstaged, false);
    bad_hunk.hunk_index = Some(summary.hunk_count);
    assert_eq!(
        block_on(read_file_diff_with_env(&handle, bad_hunk, &env_state))
            .expect_err("out-of-bounds hunk_index")
            .code,
        AppErrorCode::InvalidInput
    );
    let mut bad_chunk = make_diff_request(&snap, "many_lines.txt", DiffBasis::Unstaged, false);
    bad_chunk.hunk_index = Some(0);
    bad_chunk.chunk_index = Some(summary.total_chunks);
    assert_eq!(
        block_on(read_file_diff_with_env(&handle, bad_chunk, &env_state))
            .expect_err("out-of-bounds chunk_index")
            .code,
        AppErrorCode::InvalidInput
    );

    // B. 单行超过 128 KiB（P1-07）：严格遵守 128 KiB 分片硬上限，行内续片拼接后与原行 100% 一致
    let giant_summary = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "giant_single_line.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("giant line summary");
    assert!(giant_summary.summary_only);
    assert_eq!(giant_summary.total_lines, 3);
    assert_eq!(
        giant_summary.total_bytes,
        "prefix-line".len() + giant_line.len() + "suffix-line".len()
    );
    assert!(giant_summary.chunks.len() >= 3);
    let mut giant_raw_lines = Vec::new();
    for slice in &giant_summary.chunks {
        assert!(
            slice.byte_size <= DIFF_CHUNK_MAX_BYTES,
            "every chunk slice must strictly obey 128 KiB cap, got {}",
            slice.byte_size
        );
        let mut req = make_diff_request(&snap, "giant_single_line.txt", DiffBasis::Unstaged, false);
        req.hunk_index = Some(slice.hunk_index);
        req.chunk_index = Some(slice.chunk_index);
        let part =
            block_on(read_file_diff_with_env(&handle, req, &env_state)).expect("fetch giant chunk");
        let part_bytes: usize = part.lines.iter().map(|l| l.content.len()).sum();
        assert_eq!(part_bytes, slice.byte_size);
        assert!(part_bytes <= DIFF_CHUNK_MAX_BYTES);
        assert_eq!(part.lines.len(), slice.line_count);
        giant_raw_lines.extend(part.lines);
    }
    let giant_logical = reassemble_continuation_lines(giant_raw_lines);
    let giant_reassembled: Vec<String> = giant_logical.iter().map(|l| l.content.clone()).collect();
    assert_eq!(giant_reassembled, giant_expected);
    assert_eq!(
        giant_logical
            .iter()
            .map(|l| l.new_line_number)
            .collect::<Vec<_>>(),
        vec![Some(1), Some(2), Some(3)]
    );

    // C. 非摘要多 Hunk 文件：全量读取与按 Hunk 切片结果 100% 一致，且单片响应 chunks 仅含目标 Hunk（P1-06）
    let full_multi = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "multi_hunk.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("full multi hunk diff");
    assert!(!full_multi.summary_only);
    assert_eq!(full_multi.hunk_count, 2);
    assert_eq!(full_multi.chunks.len(), 2);

    let mut stitched_multi = Vec::new();
    for slice in &full_multi.chunks {
        let mut req = make_diff_request(&snap, "multi_hunk.txt", DiffBasis::Unstaged, false);
        req.hunk_index = Some(slice.hunk_index);
        req.chunk_index = Some(slice.chunk_index);
        let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
            .expect("fetch small hunk slice");
        assert_eq!(part.source_fingerprint, full_multi.source_fingerprint);
        assert_eq!(part.chunks.len(), 1);
        assert!(
            part.chunks
                .iter()
                .all(|c| c.hunk_index == slice.hunk_index && c.hunk_id == slice.hunk_id),
            "single-hunk response chunks must only contain slices for target hunk {}",
            slice.hunk_index
        );
        assert!(part.lines.iter().all(|l| l.hunk_id == slice.hunk_id));
        stitched_multi.extend(part.lines);
    }
    assert_eq!(stitched_multi, full_multi.lines);
}

/// 测试辅助：按 `(kind, hunk_id, old_line_number, new_line_number)` 顺序合并超长单行的行内续片
fn reassemble_continuation_lines(lines: Vec<DiffLine>) -> Vec<DiffLine> {
    let mut merged: Vec<DiffLine> = Vec::with_capacity(lines.len());
    for line in lines {
        let is_continuation = merged.last().is_some_and(|prev| {
            prev.kind != DiffLineKind::NoNewline
                && prev.kind == line.kind
                && prev.hunk_id == line.hunk_id
                && prev.old_line_number == line.old_line_number
                && prev.new_line_number == line.new_line_number
        });
        if is_continuation {
            if let Some(last) = merged.last_mut() {
                last.content.push_str(&line.content);
            }
        } else {
            merged.push(line);
        }
    }
    merged
}

#[test]
fn file_diff_p1_04_enforces_snapshot_scope_and_preserves_tracked_ignored_files() {
    use crate::repo_manager::RepoManager;

    let repo = init_fixture_repo("turret-reader-10d1-p104-scope");
    let root = repo.path();
    write_file_rel(root, ".gitignore", b"*.ignored\n*.secret\n");
    write_file_rel(root, "assets/tracked.txt", b"asset v1\n");
    write_file_rel(root, "tracked.secret", b"secret v1\n");
    assert_git_ok(root, &["add", ".gitignore", "assets/tracked.txt"]);
    assert_git_ok(root, &["add", "-f", "tracked.secret"]);
    assert_git_ok(
        root,
        &["commit", "-m", "baseline with tracked ignored file"],
    );

    // 修改已跟踪但被 .gitignore 匹配的文件，同时写入被忽略未跟踪文件
    write_file_rel(root, "tracked.secret", b"secret v2\n");
    write_file_rel(root, "untracked.ignored", b"should never be read\n");

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p104 repo");

    // 快照之后外部新写入的未跟踪文件（不在当前快照集合内）
    write_file_rel(root, "out_of_snapshot.txt", b"appeared after snapshot\n");

    // 1. 拒绝 .git 管理目录（含大小写变体与子路径）、目录路径、被忽略未跟踪文件与快照外未跟踪文件
    for disallowed in [
        ".git/HEAD",
        ".git/config",
        ".GIT/HEAD",
        "assets/.git/HEAD",
        "assets",
        "untracked.ignored",
        "out_of_snapshot.txt",
    ] {
        for basis in [DiffBasis::Unstaged, DiffBasis::Staged] {
            let err = match block_on(read_file_diff_with_env(
                &handle,
                make_diff_request(&snap, disallowed, basis, false),
                &env_state,
            )) {
                Ok(ok) => panic!(
                    "disallowed path '{disallowed}' ({basis:?}) must be rejected, got Ok({ok:?})"
                ),
                Err(err) => err,
            };
            assert_eq!(
                err.code,
                AppErrorCode::InvalidInput,
                "path '{disallowed}' ({basis:?}) should fail with InvalidInput, got {:?}",
                err
            );
        }
    }

    // 2. 保留已跟踪但被 .gitignore 忽略文件的正常 Diff 读取能力
    let tracked_ignored = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "tracked.secret", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("tracked ignored file diff must still succeed");
    assert_eq!(tracked_ignored.kind, DiffKind::Text);
    assert!(tracked_ignored
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Deletion && l.content == "secret v1"));
    assert!(tracked_ignored
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Addition && l.content == "secret v2"));
}

#[test]
fn file_diff_p1_05_detects_live_worktree_index_head_and_identity_drift() {
    use std::fmt::Write as _;

    use crate::repo_manager::RepoManager;
    use crate::thresholds::MAX_DIFF_LINES;

    let repo = init_fixture_repo("turret-reader-10d1-p105-stale");
    let root = repo.path();

    // 准备大文件（触发摘要 + 后续分片）与已暂存文件
    let mut big = String::new();
    for i in 0..(MAX_DIFF_LINES + 20) {
        let _ = writeln!(big, "orig-line-{i:04}");
    }
    write_file_rel(root, "chunked.txt", big.as_bytes());
    write_file_rel(root, "staged.txt", b"v1\n");
    assert_git_ok(root, &["add", "staged.txt"]);
    assert_git_ok(root, &["commit", "-m", "base"]);
    write_file_rel(root, "staged.txt", b"v2\n");
    assert_git_ok(root, &["add", "staged.txt"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap1) = block_on(manager.open_repo_handle(root, None)).expect("open p105 repo");

    // 1. 先获取分块摘要（绑定来源），再在未刷新快照的情况下外部修改工作区文件 -> 拉取后续分片必返 StaleState
    let summary = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap1, "chunked.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("initial summary succeeds");
    assert!(summary.summary_only);

    std::thread::sleep(Duration::from_millis(20));
    let mutated_big = big.replace("orig-line-0000", "mutated-line-0000");
    write_file_rel(root, "chunked.txt", mutated_big.as_bytes());

    let mut chunk_req = make_diff_request(&snap1, "chunked.txt", DiffBasis::Unstaged, false);
    chunk_req.hunk_index = Some(0);
    chunk_req.chunk_index = Some(0);
    let wt_drift_err = block_on(read_file_diff_with_env(&handle, chunk_req, &env_state))
        .expect_err("external worktree edit between summary and chunk must fail");
    assert_eq!(wt_drift_err.code, AppErrorCode::StaleState);
    assert_eq!(wt_drift_err.latest_state_version, Some(snap1.state_version));
    assert_eq!(wt_drift_err.latest_index_version, Some(snap1.index_version));

    // 2. 刷新后外部改写 .git/index（未刷新 handle）-> Staged 读取必返 StaleState
    let snap2 = block_on(handle.refresh_snapshot(None)).expect("refresh after wt edit");
    write_file_rel(root, "staged.txt", b"v3-external-index\n");
    assert_git_ok(root, &["add", "staged.txt"]);

    let idx_drift_err = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap2, "staged.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect_err("external index mutation without refresh must return StaleState");
    assert_eq!(idx_drift_err.code, AppErrorCode::StaleState);
    assert_eq!(
        idx_drift_err.latest_state_version,
        Some(snap2.state_version)
    );
    assert_eq!(
        idx_drift_err.latest_index_version,
        Some(snap2.index_version)
    );

    // 3. 刷新后外部推进 HEAD（空提交不改 Index 内容但移动 HEAD）-> Staged 读取必返 StaleState
    let snap3 = block_on(handle.refresh_snapshot(None)).expect("refresh after index edit");
    assert_git_ok(
        root,
        &["commit", "--allow-empty", "-m", "external head move"],
    );

    let head_drift_err = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap3, "staged.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect_err("external HEAD move without refresh must return StaleState");
    assert_eq!(head_drift_err.code, AppErrorCode::StaleState);
    assert_eq!(
        head_drift_err.latest_state_version,
        Some(snap3.state_version)
    );
    assert_eq!(
        head_drift_err.latest_index_version,
        Some(snap3.index_version)
    );

    // 4. 工作区根路径 `.git` 被移除/破坏（身份漂移）-> 必返 StaleState
    let snap4 = block_on(handle.refresh_snapshot(None)).expect("refresh after head move");
    fs::rename(root.join(".git"), root.join(".git-moved-away")).expect("move .git away");
    let identity_drift_err = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap4, "staged.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect_err("missing/replaced .git identity must return StaleState");
    assert_eq!(identity_drift_err.code, AppErrorCode::StaleState);
    assert_eq!(
        identity_drift_err.latest_state_version,
        Some(snap4.state_version)
    );
    assert_eq!(
        identity_drift_err.latest_index_version,
        Some(snap4.index_version)
    );
}

#[test]
fn file_diff_p1_06_multi_hunk_summary_and_slice_directories_match_repo_store_contract() {
    use std::fmt::Write as _;

    use crate::repo_manager::RepoManager;
    use crate::thresholds::DIFF_CHUNK_MAX_LINES;

    let repo = init_fixture_repo("turret-reader-10d1-p106-multihunk");
    let root = repo.path();

    // 构造双 Hunk 超大文件（中间隔 20 行未修改上下文，每侧各修改 > 600 行，每个 Hunk 至少跨 2 个分片）
    let mut base = String::new();
    for i in 0..700 {
        let _ = writeln!(base, "top-old-{i:04}");
    }
    for i in 0..20 {
        let _ = writeln!(base, "stable-middle-context-{i:02}");
    }
    for i in 0..900 {
        let _ = writeln!(base, "bot-old-{i:04}");
    }
    write_file_rel(root, "two_large_hunks.txt", base.as_bytes());
    assert_git_ok(root, &["add", "two_large_hunks.txt"]);
    assert_git_ok(root, &["commit", "-m", "base two large hunks"]);

    let mut modified = String::new();
    for i in 0..700 {
        let _ = writeln!(modified, "top-new-{i:04}");
    }
    for i in 0..20 {
        let _ = writeln!(modified, "stable-middle-context-{i:02}");
    }
    for i in 0..900 {
        let _ = writeln!(modified, "bot-new-{i:04}");
    }
    write_file_rel(root, "two_large_hunks.txt", modified.as_bytes());

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p106 repo");

    // 摘要包（hunk_index == None）：返回全文件双 Hunk chunks 目录
    let summary = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "two_large_hunks.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("multi-hunk summary");
    assert!(summary.summary_only);
    assert_eq!(summary.hunk_count, 2);
    let h0_slices: Vec<DiffChunkSlice> = summary
        .chunks
        .iter()
        .filter(|c| c.hunk_index == 0)
        .cloned()
        .collect();
    let h1_slices: Vec<DiffChunkSlice> = summary
        .chunks
        .iter()
        .filter(|c| c.hunk_index == 1)
        .cloned()
        .collect();
    assert!(h0_slices.len() >= 2);
    assert!(h1_slices.len() >= 2);
    assert_eq!(h0_slices[0].offset_lines, 0);
    assert_eq!(h1_slices[0].offset_lines, 0);

    // 单片响应（hunk_index == Some(hi)）：chunks 仅包含目标 hunk hi 的目录项，完全对齐 repoStore.applyDiffResponse
    for (target_hi, expected_dir) in [(0u32, &h0_slices), (1u32, &h1_slices)] {
        let mut hunk_offset_lines = 0usize;
        let mut hunk_offset_bytes = 0usize;
        for slice in expected_dir {
            assert_eq!(slice.offset_lines, hunk_offset_lines);
            assert_eq!(slice.offset_bytes, hunk_offset_bytes);
            assert!(slice.line_count <= DIFF_CHUNK_MAX_LINES);
            assert!(slice.byte_size <= DIFF_CHUNK_MAX_BYTES);

            let mut req =
                make_diff_request(&snap, "two_large_hunks.txt", DiffBasis::Unstaged, false);
            req.hunk_index = Some(target_hi);
            req.chunk_index = Some(slice.chunk_index);
            let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
                .expect("fetch multi-hunk chunk");
            assert_eq!(part.source_fingerprint, summary.source_fingerprint);
            assert_eq!(part.chunks, *expected_dir);
            assert!(part
                .chunks
                .iter()
                .all(|c| c.hunk_index == target_hi && c.hunk_id == slice.hunk_id));
            assert!(part.lines.iter().all(|l| l.hunk_id == slice.hunk_id));
            assert_eq!(part.lines.len(), slice.line_count);
            hunk_offset_lines += slice.line_count;
            hunk_offset_bytes += slice.byte_size;
        }
    }
}

#[test]
fn file_diff_p1_07_utf8_multibyte_giant_lines_split_safely_within_128kib_cap() {
    use crate::repo_manager::RepoManager;

    let repo = init_fixture_repo("turret-reader-10d1-p107-utf8");
    let root = repo.path();

    // 1 字节 ASCII 前缀 + 40,000 个 4 字节 emoji（160,001 字节），使 128 KiB（131,072）恰好落在 4 字节字符内部
    let emoji_line = format!("a{}", "🚀".repeat(40_000));
    // 50,000 个 3 字节汉字（150,000 字节），使 128 KiB 落在 3 字节汉字内部
    let cjk_line = "中".repeat(50_000);
    assert!(emoji_line.len() > DIFF_CHUNK_MAX_BYTES);
    assert!(cjk_line.len() > DIFF_CHUNK_MAX_BYTES);
    let content = format!("{emoji_line}\n{cjk_line}\n");
    write_file_rel(root, "utf8_giant.txt", content.as_bytes());

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p107 repo");

    let summary = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "utf8_giant.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("utf8 giant summary");
    assert!(summary.summary_only);
    assert_eq!(summary.total_lines, 2);
    assert_eq!(summary.total_bytes, emoji_line.len() + cjk_line.len());

    let mut all_emitted = Vec::new();
    for slice in &summary.chunks {
        assert!(slice.byte_size <= DIFF_CHUNK_MAX_BYTES);
        let mut req = make_diff_request(&snap, "utf8_giant.txt", DiffBasis::Unstaged, false);
        req.hunk_index = Some(slice.hunk_index);
        req.chunk_index = Some(slice.chunk_index);
        let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
            .expect("fetch utf8 continuation chunk");
        let part_bytes: usize = part.lines.iter().map(|l| l.content.len()).sum();
        assert_eq!(part_bytes, slice.byte_size);
        assert!(part_bytes <= DIFF_CHUNK_MAX_BYTES);
        for line in &part.lines {
            assert!(
                !line.content.contains('\u{FFFD}'),
                "UTF-8 continuation slice must never split multi-byte characters"
            );
        }
        all_emitted.extend(part.lines);
    }

    let logical = reassemble_continuation_lines(all_emitted);
    assert_eq!(logical.len(), 2);
    assert_eq!(logical[0].content, emoji_line);
    assert_eq!(logical[0].new_line_number, Some(1));
    assert_eq!(logical[1].content, cjk_line);
    assert_eq!(logical[1].new_line_number, Some(2));
}

#[test]
fn file_diff_p1_08_oversized_untracked_text_over_16mib_returns_bounded_summary_and_chunks() {
    use crate::repo_manager::RepoManager;
    use crate::thresholds::DIFF_CHUNK_MAX_LINES;

    let repo = init_fixture_repo("turret-reader-10d1-p108-oversized");
    let root = repo.path();

    // 构造略大于 16 MiB 的未跟踪纯文本（16,400 条 1024 字节常规行 + 尾部 150 KiB 多字节超长单行，无末尾换行）
    let regular_count = 16_400usize;
    let row_pad = "x".repeat(1013);
    let mut payload = Vec::with_capacity(17 * 1024 * 1024);
    for i in 0..regular_count {
        let line = format!("R{i:05}_{row_pad}\n");
        payload.extend_from_slice(line.as_bytes());
    }
    let giant_tail_line = format!("T{}", "🚀".repeat(38_000));
    assert!(giant_tail_line.len() > DIFF_CHUNK_MAX_BYTES);
    payload.extend_from_slice(giant_tail_line.as_bytes());
    assert!((payload.len() as u64) > MAX_READONLY_DIFF_FILE_BYTES);
    write_file_rel(root, "huge_untracked.txt", &payload);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p108 repo");

    let summary = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "huge_untracked.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect(">16 MiB untracked text must return bounded summary instead of InvalidInput");
    assert_eq!(summary.kind, DiffKind::Text);
    assert!(summary.summary_only);
    assert!(summary.lines.is_empty());
    assert_eq!(summary.hunk_count, 1);
    // 总逻辑行数 = regular_count + 1 条尾部超长行 + 1 条 NoNewline
    assert_eq!(summary.total_lines, regular_count + 2);
    assert!(!summary.chunks.is_empty());
    for slice in &summary.chunks {
        assert!(slice.line_count <= DIFF_CHUNK_MAX_LINES);
        assert!(slice.byte_size <= DIFF_CHUNK_MAX_BYTES);
    }

    // 读取首片并校验首行内容与行号
    let mut first_req = make_diff_request(&snap, "huge_untracked.txt", DiffBasis::Unstaged, false);
    first_req.hunk_index = Some(0);
    first_req.chunk_index = Some(0);
    let first_part = block_on(read_file_diff_with_env(&handle, first_req, &env_state))
        .expect("fetch first oversized chunk");
    assert_eq!(first_part.lines[0].new_line_number, Some(1));
    assert_eq!(first_part.lines[0].content, format!("R00000_{row_pad}"));

    // 读取末尾 3 片（包含 150 KiB 超长续片 + NoNewline）并验证无损拼接还原
    let total_chunks = summary.chunks.len();
    let start_tail = total_chunks.saturating_sub(3);
    let mut tail_lines = Vec::new();
    for ci in start_tail..total_chunks {
        let mut req = make_diff_request(&snap, "huge_untracked.txt", DiffBasis::Unstaged, false);
        req.hunk_index = Some(0);
        req.chunk_index = Some(ci as u32);
        let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
            .expect("fetch oversized tail chunk");
        let part_bytes: usize = part.lines.iter().map(|l| l.content.len()).sum();
        assert!(part_bytes <= DIFF_CHUNK_MAX_BYTES);
        tail_lines.extend(part.lines);
    }
    let logical_tail = reassemble_continuation_lines(tail_lines);
    assert!(logical_tail.iter().any(|l| {
        l.kind == DiffLineKind::Addition
            && l.new_line_number == Some((regular_count + 1) as u32)
            && l.content == giant_tail_line
    }));
    assert_eq!(
        logical_tail.last().map(|l| l.kind),
        Some(DiffLineKind::NoNewline)
    );
}

#[test]
fn file_diff_p1_09_merges_same_path_typechange_sections_and_renumbers_hunks() {
    use crate::repo_manager::RepoManager;

    // 1. 解析器单测：普通文件替换为符号链接的两区段 diff 必须完整合并并连续重编 hunk
    let typechange_patch = concat!(
        "diff --git a/typed.txt b/typed.txt\n",
        "deleted file mode 100644\n",
        "index 1111111..0000000\n",
        "--- a/typed.txt\n",
        "+++ /dev/null\n",
        "@@ -1,2 +0,0 @@\n",
        "-old regular line 1\n",
        "-old regular line 2\n",
        "diff --git a/typed.txt b/typed.txt\n",
        "new file mode 120000\n",
        "index 0000000..2222222\n",
        "--- /dev/null\n",
        "+++ b/typed.txt\n",
        "@@ -0,0 +1 @@\n",
        "+targets/real_dest.txt\n",
        "\\ No newline at end of file\n",
    );
    let parsed = parse_single_file_unified_diff(typechange_patch.as_bytes(), "typed.txt", false);
    assert_eq!(parsed.kind, DiffKind::Text);
    assert_eq!(parsed.old_mode.as_deref(), Some("100644"));
    assert_eq!(parsed.new_mode.as_deref(), Some("120000"));
    assert_eq!(parsed.old_path.as_deref(), Some("typed.txt"));
    assert_eq!(parsed.new_path.as_deref(), Some("typed.txt"));
    assert_eq!(parsed.hunks.len(), 2);
    assert_eq!(parsed.hunks[0].hunk_index, 0);
    assert_eq!(parsed.hunks[0].hunk_id, "hunk-0");
    assert!(parsed.hunks[0]
        .lines
        .iter()
        .all(|l| l.hunk_id == "hunk-0" && l.kind == DiffLineKind::Deletion));
    assert_eq!(parsed.hunks[1].hunk_index, 1);
    assert_eq!(parsed.hunks[1].hunk_id, "hunk-1");
    assert!(parsed.hunks[1].lines.iter().all(|l| l.hunk_id == "hunk-1"));
    assert_eq!(parsed.hunks[1].lines[0].content, "targets/real_dest.txt");

    // 确认重命名 + 旧路径新建两区段不会被误合并，仍精准选中目标新路径区段
    let rename_plus_recreate = concat!(
        "diff --git a/old.txt b/new.txt\n",
        "similarity index 100%\n",
        "rename from old.txt\n",
        "rename to new.txt\n",
        "diff --git a/old.txt b/old.txt\n",
        "new file mode 100644\n",
        "index 0000000..3333333\n",
        "--- /dev/null\n",
        "+++ b/old.txt\n",
        "@@ -0,0 +1 @@\n",
        "+unrelated recreated content\n",
    );
    let parsed_rename =
        parse_single_file_unified_diff(rename_plus_recreate.as_bytes(), "new.txt", false);
    assert_eq!(parsed_rename.kind, DiffKind::RenameOnly);
    assert_eq!(parsed_rename.old_path.as_deref(), Some("old.txt"));
    assert_eq!(parsed_rename.new_path.as_deref(), Some("new.txt"));
    assert!(parsed_rename.hunks.is_empty());

    // 2. 真实 Git 仓库 Staged TypeChange（跨平台通过 update-index --cacheinfo 120000 构造）端到端验证
    let repo = init_fixture_repo("turret-reader-10d1-p109-typechange");
    let root = repo.path();
    write_file_rel(root, "typed.txt", b"regular line 1\nregular line 2\n");
    assert_git_ok(root, &["add", "typed.txt"]);
    assert_git_ok(root, &["commit", "-m", "commit regular file"]);

    let blob_tmp = ExclusiveTempDir::new_or_panic("turret-reader-p109-blob");
    let target_payload_path = blob_tmp.path().join("link_target");
    fs::write(&target_payload_path, b"targets/symlink_dest.txt").expect("write target blob");
    let target_oid = assert_git_ok(
        root,
        &[
            "hash-object",
            "-w",
            target_payload_path.to_str().expect("temp path utf-8"),
        ],
    )
    .trim()
    .to_string();
    assert_git_ok(
        root,
        &[
            "update-index",
            "--cacheinfo",
            &format!("120000,{target_oid},typed.txt"),
        ],
    );

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p109 repo");

    let diff = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "typed.txt", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("staged typechange diff");
    assert_eq!(diff.kind, DiffKind::Text);
    assert_eq!(diff.old_mode.as_deref(), Some("100644"));
    assert_eq!(diff.new_mode.as_deref(), Some("120000"));
    assert_eq!(diff.hunk_count, 2);
    assert!(diff.lines.iter().any(|l| l.hunk_id == "hunk-0"
        && l.kind == DiffLineKind::Deletion
        && l.content == "regular line 1"));
    assert!(diff.lines.iter().any(|l| l.hunk_id == "hunk-1"
        && l.kind == DiffLineKind::Addition
        && l.content == "targets/symlink_dest.txt"));
}

#[test]
fn file_diff_p1_10_untracked_direct_builder_is_immune_to_patch_header_injection() {
    use crate::repo_manager::RepoManager;

    // 1. 直接测试含换行及伪造 `Binary files ... differ` 的恶意文件名不会触发误分类或丢行
    let tricky_name = "evil\nBinary files /dev/null and b/evil differ\n@@ -1 +1 @@\nname.txt";
    let file_body =
        b"diff --git a/fake b/fake\nBinary files /dev/null and b/fake differ\nreal line 3\n";
    let parsed = build_untracked_text_parsed_diff(tricky_name, 0o100644, file_body);
    assert_eq!(parsed.kind, DiffKind::Text);
    assert_eq!(parsed.new_path.as_deref(), Some(tricky_name));
    assert_eq!(parsed.new_mode.as_deref(), Some("100644"));
    assert_eq!(parsed.hunks.len(), 1);
    assert_eq!(parsed.hunks[0].lines.len(), 3);
    assert_eq!(parsed.hunks[0].lines[0].content, "diff --git a/fake b/fake");
    assert_eq!(
        parsed.hunks[0].lines[1].content,
        "Binary files /dev/null and b/fake differ"
    );
    assert_eq!(parsed.hunks[0].lines[2].content, "real line 3");

    // 2. 真实仓库未跟踪文本文件正文包含补丁头与 Binary 标记时端到端保持完整文本行
    let repo = init_fixture_repo("turret-reader-10d1-p110-untracked");
    let root = repo.path();
    write_file_rel(root, "patch_like.txt", file_body);
    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p110 repo");
    let diff = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "patch_like.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("untracked patch-like text diff");
    assert_eq!(diff.kind, DiffKind::Text);
    assert_eq!(diff.total_lines, 3);
    assert_eq!(
        diff.lines[1].content,
        "Binary files /dev/null and b/fake differ"
    );
}

#[test]
fn file_diff_p2_01_staged_deleted_binary_reports_real_head_blob_size_and_unknown_fallback() {
    use crate::repo_manager::RepoManager;

    let repo = init_fixture_repo("turret-reader-10d1-p201-bin-del");
    let root = repo.path();
    let mut bin_payload = vec![0xab; 256 * 1024];
    bin_payload[0] = 0x89;
    bin_payload[4] = 0x00;
    write_file_rel(root, "assets/deleted.bin", &bin_payload);
    assert_git_ok(root, &["add", "assets/deleted.bin"]);
    assert_git_ok(root, &["commit", "-m", "add 256 KiB binary"]);

    // 暂存删除该二进制文件
    assert_git_ok(root, &["rm", "assets/deleted.bin"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p201 repo");

    let diff = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "assets/deleted.bin", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("staged deleted binary diff");
    assert_eq!(diff.kind, DiffKind::Binary);
    assert!(diff.summary_only);
    assert_eq!(diff.total_bytes, 256 * 1024);
    let summary_text = diff
        .content_text
        .as_deref()
        .expect("binary summary content_text");
    assert!(
        summary_text.contains("262144 bytes"),
        "expected HEAD blob size 262144 bytes in summary, got: {summary_text}"
    );

    // 无法获取体积时明确标识 unknown size，不误报补丁头长度或 0 bytes
    let unknown_text = format_binary_summary_text("ghost.bin", None, None);
    assert!(unknown_text.contains("unknown size"));
    assert!(!unknown_text.contains("0 bytes"));
}

#[test]
fn file_diff_p1_07_compound_rename_and_chmod_same_blob_for_text_and_binary() {
    use crate::repo_manager::RepoManager;

    let repo = init_fixture_repo("turret-reader-p107-compound-meta");
    let root = repo.path();

    // 1. 准备文本脚本、二进制文件、以及对照组文件
    write_file_rel(root, "scripts/old_run.sh", b"#!/bin/sh\necho turret\n");
    let bin_blob: &[u8] = &[0x00, 0x01, 0x02, 0xFE, 0xFF, 0x00, b'B', b'I', b'N'];
    write_file_rel(root, "assets/old_data.bin", bin_blob);
    write_file_rel(
        root,
        "scripts/ws_old.sh",
        b"#!/bin/sh\nline1=alpha\nline2=beta\nline3=gamma\nline4=delta\necho hi\n",
    );
    assert_git_ok(
        root,
        &[
            "add",
            "scripts/old_run.sh",
            "assets/old_data.bin",
            "scripts/ws_old.sh",
        ],
    );
    assert_git_ok(root, &["commit", "-m", "seed compound metadata fixtures"]);

    // 2. 同 blob 同时改名 + chmod (100644 -> 100755)：文本脚本与二进制文件
    assert_git_ok(root, &["mv", "scripts/old_run.sh", "scripts/new_run.sh"]);
    assert_git_ok(root, &["update-index", "--chmod=+x", "scripts/new_run.sh"]);

    assert_git_ok(root, &["mv", "assets/old_data.bin", "assets/new_data.bin"]);
    assert_git_ok(root, &["update-index", "--chmod=+x", "assets/new_data.bin"]);

    // 3. 对照组：改名 + chmod + 修改缩进空白（真实 blob 不同且保留高相似度触发 -M，即使 ignore_whitespace=true 也不应误判纯元数据）
    assert_git_ok(root, &["mv", "scripts/ws_old.sh", "scripts/ws_new.sh"]);
    write_file_rel(
        root,
        "scripts/ws_new.sh",
        b"#!/bin/sh\nline1=alpha\nline2=beta\nline3=gamma\nline4=delta\n    echo hi\n",
    );
    assert_git_ok(root, &["add", "scripts/ws_new.sh"]);
    assert_git_ok(root, &["update-index", "--chmod=+x", "scripts/ws_new.sh"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) =
        block_on(manager.open_repo_handle(root, None)).expect("open p107 compound meta repo");

    // 校验文本脚本复合纯元数据：RenameOnly + 双侧路径 + 双侧 Mode + 零伪文本 patch
    let text_meta = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "scripts/new_run.sh", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("compound text rename+chmod diff");
    assert_eq!(text_meta.kind, DiffKind::RenameOnly);
    assert_eq!(text_meta.old_path.as_deref(), Some("scripts/old_run.sh"));
    assert_eq!(text_meta.new_path.as_deref(), Some("scripts/new_run.sh"));
    assert_eq!(text_meta.old_mode.as_deref(), Some("100644"));
    assert_eq!(text_meta.new_mode.as_deref(), Some("100755"));
    assert!(text_meta.lines.is_empty());
    assert_eq!(text_meta.hunk_count, 0);
    assert!(text_meta.content_text.is_none());
    assert!(text_meta.image_diff.is_none());

    // 校验二进制文件复合纯元数据：同样是 RenameOnly，绝不误入 DiffKind::Binary
    let bin_meta = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "assets/new_data.bin", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("compound binary rename+chmod diff");
    assert_eq!(bin_meta.kind, DiffKind::RenameOnly);
    assert_eq!(bin_meta.old_path.as_deref(), Some("assets/old_data.bin"));
    assert_eq!(bin_meta.new_path.as_deref(), Some("assets/new_data.bin"));
    assert_eq!(bin_meta.old_mode.as_deref(), Some("100644"));
    assert_eq!(bin_meta.new_mode.as_deref(), Some("100755"));
    assert!(bin_meta.lines.is_empty());
    assert_eq!(bin_meta.hunk_count, 0);
    assert!(bin_meta.content_text.is_none());
    assert!(bin_meta.image_diff.is_none());

    // 校验对照组：内容有空白差异 + 改名 + chmod，在 ignore_whitespace=true 下仍保持 DiffKind::Text
    let ws_mixed = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "scripts/ws_new.sh", DiffBasis::Staged, true),
        &env_state,
    ))
    .expect("mixed rename+chmod+whitespace diff");
    assert_eq!(ws_mixed.kind, DiffKind::Text);
    assert_eq!(ws_mixed.old_path.as_deref(), Some("scripts/ws_old.sh"));
    assert_eq!(ws_mixed.new_path.as_deref(), Some("scripts/ws_new.sh"));
    assert_eq!(ws_mixed.old_mode.as_deref(), Some("100644"));
    assert_eq!(ws_mixed.new_mode.as_deref(), Some("100755"));

    // 校验 unified diff 解析器直接解析含 old mode / new mode + rename from / rename to 的纯元数据补丁
    let raw_compound_patch = concat!(
        "diff --git a/a.sh b/b.sh\n",
        "old mode 100644\n",
        "new mode 100755\n",
        "similarity index 100%\n",
        "rename from a.sh\n",
        "rename to b.sh\n",
    );
    let parsed = parse_single_file_unified_diff(raw_compound_patch.as_bytes(), "b.sh", false);
    assert_eq!(parsed.kind, DiffKind::RenameOnly);
    assert_eq!(parsed.old_path.as_deref(), Some("a.sh"));
    assert_eq!(parsed.new_path.as_deref(), Some("b.sh"));
    assert_eq!(parsed.old_mode.as_deref(), Some("100644"));
    assert_eq!(parsed.new_mode.as_deref(), Some("100755"));
    assert!(parsed.hunks.is_empty());
}

#[test]
fn resolve_image_preview_handle_strict_checks_basis_side_fingerprint_and_version() {
    use crate::repo_manager::RepoManager;

    const MINIMAL_1X1_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB4, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    let repo = init_fixture_repo("turret-reader-strict-preview");
    let root = repo.path();
    write_file_rel(root, "img.png", MINIMAL_1X1_PNG);
    assert_git_ok(root, &["add", "img.png"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) =
        block_on(manager.open_repo_handle(root, None)).expect("open strict preview repo");

    let diff = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "img.png", DiffBasis::Staged, false),
        &env_state,
    ))
    .expect("staged image diff");
    let new_side = diff
        .image_diff
        .as_ref()
        .and_then(|m| m.new_side.as_ref())
        .expect("new side");
    let h_str = new_side.preview_handle.as_deref().expect("preview handle");

    let payload = resolve_image_preview_handle_strict(
        h_str,
        &snap.repo_id,
        DiffBasis::Staged,
        snap.state_version,
        snap.index_version,
        "new",
        &new_side.fingerprint,
    )
    .expect("strict resolve must succeed for matching tuple");
    assert_eq!(payload.bytes, MINIMAL_1X1_PNG);
    assert_eq!(payload.mime_type, "image/png");

    let reason_of = |err: AppError| -> Option<String> {
        err.details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string)
    };

    assert_eq!(
        reason_of(
            resolve_image_preview_handle_strict(
                h_str,
                &snap.repo_id,
                DiffBasis::Unstaged,
                snap.state_version,
                snap.index_version,
                "new",
                &new_side.fingerprint,
            )
            .expect_err("wrong basis must fail")
        )
        .as_deref(),
        Some("preview_forbidden_mismatch")
    );
    assert_eq!(
        reason_of(
            resolve_image_preview_handle_strict(
                h_str,
                &snap.repo_id,
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "old",
                &new_side.fingerprint,
            )
            .expect_err("wrong side must fail")
        )
        .as_deref(),
        Some("preview_forbidden_mismatch")
    );
    assert_eq!(
        reason_of(
            resolve_image_preview_handle_strict(
                h_str,
                &snap.repo_id,
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "new",
                "sha256:bad",
            )
            .expect_err("wrong fingerprint must fail")
        )
        .as_deref(),
        Some("preview_forbidden_mismatch")
    );
    assert_eq!(
        reason_of(
            resolve_image_preview_handle_strict(
                h_str,
                &snap.repo_id,
                DiffBasis::Staged,
                snap.state_version + 1,
                snap.index_version,
                "new",
                &new_side.fingerprint,
            )
            .expect_err("wrong state_version must fail")
        )
        .as_deref(),
        Some("preview_version_mismatch")
    );
    assert_eq!(
        reason_of(
            resolve_image_preview_handle_strict(
                "invalid-handle",
                &snap.repo_id,
                DiffBasis::Staged,
                snap.state_version,
                snap.index_version,
                "new",
                &new_side.fingerprint,
            )
            .expect_err("malformed handle must fail")
        )
        .as_deref(),
        Some("invalid_preview_params")
    );

    let _ = release_image_previews_for_repo(&snap.repo_id);
}

#[test]
fn readonly_git_command_explicitly_binds_repo_identity_and_strips_interfering_git_env() {
    let env_state = EnvFixState::new();
    let runner = ProcessRunner::new(env_state);

    let wt = PathBuf::from("/tmp/turret-binding-wt");
    let git_dir = PathBuf::from("/tmp/turret-binding-wt/.git");
    let normal_binding = GitRepoBinding {
        worktree_root: wt.clone(),
        git_dir: git_dir.clone(),
        common_dir: git_dir.clone(),
        is_linked_worktree: false,
    };
    let cmd_normal = build_readonly_git_command(
        &runner,
        &wt,
        Some(&normal_binding),
        &[],
        &[OsString::from("status")],
    )
    .expect("build normal readonly git command");
    let envs_normal: HashMap<OsString, Option<OsString>> = cmd_normal
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
        .collect();
    assert_eq!(
        envs_normal.get(OsStr::new("GIT_DIR")),
        Some(&Some(path_for_git_env(&git_dir)))
    );
    assert_eq!(
        envs_normal.get(OsStr::new("GIT_WORK_TREE")),
        Some(&Some(path_for_git_env(&wt)))
    );
    assert_eq!(
        envs_normal.get(OsStr::new("GIT_OPTIONAL_LOCKS")),
        Some(&Some(OsString::from("0")))
    );
    assert_eq!(envs_normal.get(OsStr::new("GIT_COMMON_DIR")), Some(&None));
    assert_eq!(envs_normal.get(OsStr::new("GIT_INDEX_FILE")), Some(&None));
    assert_eq!(
        envs_normal.get(OsStr::new("GIT_OBJECT_DIRECTORY")),
        Some(&None)
    );

    // 关联工作树（common_dir != git_dir）必须显式绑定 GIT_COMMON_DIR
    let common_dir = PathBuf::from("/tmp/turret-binding-main/.git");
    let linked_git_dir = PathBuf::from("/tmp/turret-binding-main/.git/worktrees/wt1");
    let linked_binding = GitRepoBinding {
        worktree_root: wt.clone(),
        git_dir: linked_git_dir.clone(),
        common_dir: common_dir.clone(),
        is_linked_worktree: true,
    };
    let cmd_linked = build_readonly_git_command(
        &runner,
        &wt,
        Some(&linked_binding),
        &[],
        &[OsString::from("status")],
    )
    .expect("build linked readonly git command");
    let envs_linked: HashMap<OsString, Option<OsString>> = cmd_linked
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
        .collect();
    assert_eq!(
        envs_linked.get(OsStr::new("GIT_DIR")),
        Some(&Some(path_for_git_env(&linked_git_dir)))
    );
    assert_eq!(
        envs_linked.get(OsStr::new("GIT_WORK_TREE")),
        Some(&Some(path_for_git_env(&wt)))
    );
    assert_eq!(
        envs_linked.get(OsStr::new("GIT_COMMON_DIR")),
        Some(&Some(path_for_git_env(&common_dir)))
    );
}

#[test]
fn fixed_snapshot_read_rejects_mid_read_git_pointer_drift_with_stale_state() {
    use crate::repo_manager::RepoManager;

    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-10b-p002-fixed-drift");
    let root_a = sandbox.path().join("repo-a");
    let root_b = sandbox.path().join("repo-b");
    let git_store = sandbox.path().join("git-store");
    fs::create_dir_all(&root_a).expect("create repo-a");
    fs::create_dir_all(&root_b).expect("create repo-b");
    fs::create_dir_all(&git_store).expect("create git-store");

    // 初始化仓 A 并将其 .git 目录迁移至独立 gitdir，用 `.git` 指针文件指向仓 A
    assert_git_ok(&root_a, &["init"]);
    assert_git_ok(&root_a, &["config", "--local", "user.name", "Turret Test"]);
    assert_git_ok(
        &root_a,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&root_a, &["config", "--local", "core.autocrlf", "false"]);
    write_file_rel(&root_a, "app.txt", b"base\n");
    assert_git_ok(&root_a, &["add", "app.txt"]);
    assert_git_ok(&root_a, &["commit", "-m", "init repo-a"]);

    let real_git_a = git_store.join("repo-a.git");
    fs::rename(root_a.join(".git"), &real_git_a).expect("move repo-a .git");
    let pointer_a = format!("gitdir: {}\n", real_git_a.display());
    fs::write(root_a.join(".git"), &pointer_a).expect("write repo-a .git pointer");

    // 制造同时包含 Staged 与 Unstaged 的变更
    write_file_rel(&root_a, "app.txt", b"base\nstaged-change\n");
    assert_git_ok(&root_a, &["add", "app.txt"]);
    write_file_rel(
        &root_a,
        "app.txt",
        b"base\nstaged-change\nunstaged-change\n",
    );

    // 初始化独立仓 B 作为漂移目标
    assert_git_ok(&root_b, &["init"]);
    assert_git_ok(&root_b, &["config", "--local", "user.name", "Turret Test"]);
    assert_git_ok(
        &root_b,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    write_file_rel(&root_b, "other.txt", b"repo-b\n");
    assert_git_ok(&root_b, &["add", "other.txt"]);
    assert_git_ok(&root_b, &["commit", "-m", "init repo-b"]);
    let real_git_b = root_b.join(".git");
    let pointer_b = format!("gitdir: {}\n", real_git_b.display());

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, _snap) =
        block_on(manager.open_repo_handle(&root_a, None)).expect("open repo-a handle");
    let fixed = handle.latest_fixed_index_snapshot();

    // 1. Staged 固定快照路径：最后一次异步读取完成后、返回前 `.git` 指针被切向仓 B -> 立即拒绝并返回 StaleState
    let dot_git_for_staged = root_a.join(".git");
    let pointer_b_for_staged = pointer_b.clone();
    let staged_err = block_on(read_raw_diff_for_fixed_snapshot_internal(
        &fixed,
        RawDiffBasis::Staged,
        Some("app.txt"),
        &env_state,
        None,
        None,
        Some(Box::new(move || {
            fs::write(&dot_git_for_staged, &pointer_b_for_staged)
                .expect("tamper .git pointer during staged fixed read");
        })),
    ))
    .expect_err("mid-read .git drift during staged fixed snapshot read must fail");
    assert_eq!(staged_err.code, AppErrorCode::StaleState);
    assert_eq!(staged_err.latest_index_version, Some(fixed.index_version));

    // 恢复仓 A `.git` 指针后再测 Unstaged 路径
    fs::write(root_a.join(".git"), &pointer_a).expect("restore repo-a .git pointer");
    let dot_git_for_unstaged = root_a.join(".git");
    let pointer_b_for_unstaged = pointer_b.clone();
    let unstaged_err = block_on(read_raw_diff_for_fixed_snapshot_internal(
        &fixed,
        RawDiffBasis::Unstaged,
        Some("app.txt"),
        &env_state,
        None,
        None,
        Some(Box::new(move || {
            fs::write(&dot_git_for_unstaged, &pointer_b_for_unstaged)
                .expect("tamper .git pointer during unstaged fixed read");
        })),
    ))
    .expect_err("mid-read .git drift during unstaged fixed snapshot read must fail");
    assert_eq!(unstaged_err.code, AppErrorCode::StaleState);
    assert_eq!(unstaged_err.latest_index_version, Some(fixed.index_version));
}

#[test]
fn read_file_diff_cache_hit_rejects_git_pointer_drift_with_stale_state() {
    use crate::repo_manager::RepoManager;

    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-10b-p002-diff-cache-drift");
    let root_a = sandbox.path().join("repo-a");
    let root_b = sandbox.path().join("repo-b");
    let git_store = sandbox.path().join("git-store");
    fs::create_dir_all(&root_a).expect("create repo-a");
    fs::create_dir_all(&root_b).expect("create repo-b");
    fs::create_dir_all(&git_store).expect("create git-store");

    assert_git_ok(&root_a, &["init"]);
    assert_git_ok(&root_a, &["config", "--local", "user.name", "Turret Test"]);
    assert_git_ok(
        &root_a,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&root_a, &["config", "--local", "core.autocrlf", "false"]);
    write_file_rel(&root_a, "notes.txt", b"v1\n");
    assert_git_ok(&root_a, &["add", "notes.txt"]);
    assert_git_ok(&root_a, &["commit", "-m", "init repo-a"]);

    let real_git_a = git_store.join("repo-a.git");
    fs::rename(root_a.join(".git"), &real_git_a).expect("move repo-a .git");
    fs::write(
        root_a.join(".git"),
        format!("gitdir: {}\n", real_git_a.display()),
    )
    .expect("write repo-a .git pointer");
    write_file_rel(&root_a, "notes.txt", b"v1\nv2\n");

    assert_git_ok(&root_b, &["init"]);
    assert_git_ok(&root_b, &["config", "--local", "user.name", "Turret Test"]);
    assert_git_ok(
        &root_b,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    write_file_rel(&root_b, "notes.txt", b"other\n");
    assert_git_ok(&root_b, &["add", "notes.txt"]);
    assert_git_ok(&root_b, &["commit", "-m", "init repo-b"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(&root_a, None)).expect("open repo-a");

    // 首次读取写入 Diff 会话缓存
    let first = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "notes.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("initial diff read must succeed");
    assert_eq!(first.kind, DiffKind::Text);

    // 将工作区 `.git` 指针漂移到仓 B 后再次读取，绝不得复用旧缓存返回数据
    fs::write(
        root_a.join(".git"),
        format!("gitdir: {}\n", root_b.join(".git").display()),
    )
    .expect("drift .git pointer to repo-b");

    let drifted_err = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "notes.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect_err("cached diff read after .git drift must return StaleState");
    assert_eq!(drifted_err.code, AppErrorCode::StaleState);
    assert_eq!(drifted_err.latest_state_version, Some(snap.state_version));
    assert_eq!(drifted_err.latest_index_version, Some(snap.index_version));
}

fn build_png_with_chunks(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    for (chunk_type, payload) in chunks {
        let len = u32::try_from(payload.len()).expect("png chunk len fits u32");
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(*chunk_type);
        out.extend_from_slice(payload);
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    }
    out
}

fn make_ihdr_payload(width: u32, height: u32) -> [u8; 13] {
    let mut payload = [0u8; 13];
    payload[0..4].copy_from_slice(&width.to_be_bytes());
    payload[4..8].copy_from_slice(&height.to_be_bytes());
    payload[8] = 8; // bit depth
    payload[9] = 6; // RGBA
    payload[10] = 0; // compression
    payload[11] = 0; // filter
    payload[12] = 0; // interlace
    payload
}

fn create_test_dir_symlink(target: &Path, link_path: &Path) -> Result<(), String> {
    if platform::current_platform() == PlatformTarget::Windows {
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/D"])
            .arg(link_path)
            .arg(target)
            .status()
            .map_err(|err| format!("spawn cmd mklink failed: {err}"))?;
        if !status.success() {
            return Err(format!("mklink /D failed with status: {status}"));
        }
    } else {
        let status = Command::new("ln")
            .args(["-s"])
            .arg(target)
            .arg(link_path)
            .status()
            .map_err(|err| format!("spawn ln -s failed: {err}"))?;
        if !status.success() {
            return Err(format!("ln -s failed with status: {status}"));
        }
    }
    Ok(())
}

#[test]
fn parse_png_dimensions_requires_first_ihdr_and_non_empty_idat_before_iend() {
    use crate::repo_manager::RepoManager;

    let ihdr_buf = make_ihdr_payload(4, 3);
    let ihdr: &[u8] = &ihdr_buf;
    let empty: &[u8] = &[];
    let idat_bytes: &[u8] = &[0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01];
    let idat_tail: &[u8] = &[0x01, 0x00];
    let text_bytes: &[u8] = b"k\0v";

    // 1. 合法 PNG（首块 IHDR + 非空 IDAT + IEND）以及连续多块 IDAT（含 0 字节 + 非空）应通过
    let valid_single =
        build_png_with_chunks(&[(b"IHDR", ihdr), (b"IDAT", idat_bytes), (b"IEND", empty)]);
    assert_eq!(parse_png_dimensions(&valid_single, false), Ok((4, 3)));

    let valid_multi_idat = build_png_with_chunks(&[
        (b"IHDR", ihdr),
        (b"IDAT", empty),
        (b"IDAT", idat_bytes),
        (b"IDAT", idat_tail),
        (b"IEND", empty),
    ]);
    assert_eq!(parse_png_dimensions(&valid_multi_idat, false), Ok((4, 3)));

    // 前缀探测模式（>10 MiB 截断前 64 KiB）只需完整签名与 IHDR 元信息
    assert_eq!(parse_png_dimensions(&valid_single[..29], true), Ok((4, 3)));

    // 2. 缺失 IDAT 的空壳 PNG（仅 IHDR + IEND）必须拒绝
    let shell_no_idat = build_png_with_chunks(&[(b"IHDR", ihdr), (b"IEND", empty)]);
    let no_idat_err =
        parse_png_dimensions(&shell_no_idat, false).expect_err("PNG missing IDAT must be rejected");
    assert!(
        no_idat_err.contains("missing IDAT"),
        "unexpected error: {no_idat_err}"
    );

    // 3. 仅含 0 长度 IDAT 的空壳 PNG 必须拒绝
    let shell_zero_idat =
        build_png_with_chunks(&[(b"IHDR", ihdr), (b"IDAT", empty), (b"IEND", empty)]);
    let zero_idat_err = parse_png_dimensions(&shell_zero_idat, false)
        .expect_err("PNG with only zero-length IDAT must be rejected");
    assert!(
        zero_idat_err.contains("empty zero-length IDAT"),
        "unexpected error: {zero_idat_err}"
    );

    let shell_two_zero_idat = build_png_with_chunks(&[
        (b"IHDR", ihdr),
        (b"IDAT", empty),
        (b"IDAT", empty),
        (b"IEND", empty),
    ]);
    assert!(parse_png_dimensions(&shell_two_zero_idat, false).is_err());

    // 4. IDAT 位于 IEND 之后必须拒绝
    let idat_after_iend =
        build_png_with_chunks(&[(b"IHDR", ihdr), (b"IEND", empty), (b"IDAT", idat_bytes)]);
    assert!(parse_png_dimensions(&idat_after_iend, false).is_err());

    // 5. 非 IHDR 位于首个 chunk（例如 tEXt 在前）必须拒绝
    let text_before_ihdr = build_png_with_chunks(&[
        (b"tEXt", text_bytes),
        (b"IHDR", ihdr),
        (b"IDAT", idat_bytes),
        (b"IEND", empty),
    ]);
    assert!(parse_png_dimensions(&text_before_ihdr, false).is_err());

    // 6. 重复 IHDR 必须拒绝
    let dup_ihdr = build_png_with_chunks(&[
        (b"IHDR", ihdr),
        (b"IHDR", ihdr),
        (b"IDAT", idat_bytes),
        (b"IEND", empty),
    ]);
    let dup_err =
        parse_png_dimensions(&dup_ihdr, false).expect_err("duplicate IHDR chunk must be rejected");
    assert!(
        dup_err.contains("duplicate PNG IHDR"),
        "unexpected error: {dup_err}"
    );

    // 7. 非连续 IDAT（中间夹杂其他 chunk）必须拒绝
    let split_idat = build_png_with_chunks(&[
        (b"IHDR", ihdr),
        (b"IDAT", idat_bytes),
        (b"tEXt", text_bytes),
        (b"IDAT", idat_bytes),
        (b"IEND", empty),
    ]);
    let split_err = parse_png_dimensions(&split_idat, false)
        .expect_err("non-consecutive IDAT chunks must be rejected");
    assert!(
        split_err.contains("non-consecutive"),
        "unexpected error: {split_err}"
    );

    // 8. 端到端通过 read_file_diff_with_env 验证空壳 PNG 绝不签发预览句柄且返回 Corrupted 诊断
    let repo = init_fixture_repo("turret-reader-p013-shell-png");
    let root = repo.path();
    write_file_rel(root, "shell_no_idat.png", &shell_no_idat);
    write_file_rel(root, "shell_zero_idat.png", &shell_zero_idat);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) =
        block_on(manager.open_repo_handle(root, None)).expect("open shell png repo");

    for fname in ["shell_no_idat.png", "shell_zero_idat.png"] {
        let diff = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, fname, DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("shell PNG must return controlled corrupted diff response");
        assert_eq!(diff.kind, DiffKind::Image);
        let side = diff
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .expect("shell PNG new_side metadata");
        assert!(
            side.preview_handle.is_none(),
            "shell PNG '{fname}' must never be issued a preview handle"
        );
        assert_eq!(side.width, 0);
        assert_eq!(side.height, 0);
        assert!(
            diff.content_text
                .as_deref()
                .unwrap_or("")
                .contains("Corrupted 'png'"),
            "shell PNG '{fname}' must report Corrupted png diagnostic, got: {:?}",
            diff.content_text
        );
    }
}

#[test]
fn fixed_snapshot_and_diff_reject_double_drift_and_common_dir_drift_using_frozen_identity() {
    use crate::repo_manager::RepoManager;

    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p101-double-drift");
    let slot_path = sandbox.path().join("slot");
    let moved_a = sandbox.path().join("repo-a-moved");
    let repo_b = sandbox.path().join("repo-b");
    fs::create_dir_all(&slot_path).expect("create slot repo-a");
    fs::create_dir_all(&repo_b).expect("create repo-b");

    // 初始化仓 A（在 slot 路径下）并制造 Staged 与 Unstaged 变更
    assert_git_ok(&slot_path, &["init"]);
    assert_git_ok(
        &slot_path,
        &["config", "--local", "user.name", "Turret Test"],
    );
    assert_git_ok(
        &slot_path,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&slot_path, &["config", "--local", "core.autocrlf", "false"]);
    write_file_rel(&slot_path, "item.txt", b"a-base\n");
    assert_git_ok(&slot_path, &["add", "item.txt"]);
    assert_git_ok(&slot_path, &["commit", "-m", "init a"]);
    write_file_rel(&slot_path, "item.txt", b"a-base\na-staged\n");
    assert_git_ok(&slot_path, &["add", "item.txt"]);
    write_file_rel(&slot_path, "item.txt", b"a-base\na-staged\na-unstaged\n");

    // 初始化独立仓 B
    assert_git_ok(&repo_b, &["init"]);
    assert_git_ok(&repo_b, &["config", "--local", "user.name", "Turret Test"]);
    assert_git_ok(
        &repo_b,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    write_file_rel(&repo_b, "item.txt", b"b-base\n");
    assert_git_ok(&repo_b, &["add", "item.txt"]);
    assert_git_ok(&repo_b, &["commit", "-m", "init b"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle_a, snap_a) =
        block_on(manager.open_repo_handle(&slot_path, None)).expect("open repo-a at slot");
    let fixed_a = handle_a.latest_fixed_index_snapshot();
    assert_eq!(
        fixed_a.frozen_canonical_identity(),
        (
            handle_a.worktree_root(),
            handle_a.git_dir(),
            handle_a.common_dir(),
            handle_a.is_linked_worktree(),
        )
    );

    // 1. 双漂移测试：将原工作区目录移走并在原路径建立指向 repo-b 的目录符号链接；
    //    若预期路径被重新 canonicalize 会造成双漂移漏检，冻结预期身份必须精准返回 StaleState
    fs::rename(&slot_path, &moved_a).expect("move slot repo-a away");
    let swapped = create_test_dir_symlink(&repo_b, &slot_path).is_ok();
    if platform::current_platform() != PlatformTarget::Windows {
        assert!(swapped, "POSIX directory symlink swap must succeed");
    }
    if swapped {
        let fixed_staged_err = block_on(read_raw_diff_for_fixed_snapshot(
            &fixed_a,
            RawDiffBasis::Staged,
            Some("item.txt"),
            &env_state,
            None,
        ))
        .expect_err("double-drift symlink swap must be rejected on staged fixed diff");
        assert_eq!(fixed_staged_err.code, AppErrorCode::StaleState);

        let fixed_unstaged_err = block_on(read_raw_diff_for_fixed_snapshot(
            &fixed_a,
            RawDiffBasis::Unstaged,
            Some("item.txt"),
            &env_state,
            None,
        ))
        .expect_err("double-drift symlink swap must be rejected on unstaged fixed diff");
        assert_eq!(fixed_unstaged_err.code, AppErrorCode::StaleState);

        let handle_fixed_err = block_on(read_raw_diff_for_handle_fixed_snapshot(
            &handle_a,
            &fixed_a,
            RawDiffBasis::Staged,
            Some("item.txt"),
            &env_state,
            None,
        ))
        .expect_err("double-drift symlink swap must be rejected on handle fixed diff");
        assert_eq!(handle_fixed_err.code, AppErrorCode::StaleState);

        let file_diff_err = block_on(read_file_diff_with_env(
            &handle_a,
            make_diff_request(&snap_a, "item.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect_err("double-drift symlink swap must be rejected on read_file_diff");
        assert_eq!(file_diff_err.code, AppErrorCode::StaleState);
    }

    // 2. 关联工作树 common_dir 漂移测试（全平台无符号链接特权依赖）：
    //    保持 worktree_root 与 git_dir 路径不变，仅篡改 linked worktree 的 commondir 指向仓 B 的 `.git`
    let linked_wt = sandbox.path().join("linked-wt");
    let linked_wt_str = linked_wt.to_string_lossy().into_owned();
    assert_git_ok(
        &moved_a,
        &["worktree", "add", "-b", "wt-drift", &linked_wt_str, "HEAD"],
    );
    write_file_rel(&linked_wt, "item.txt", b"a-base\nlinked-change\n");

    let (wt_handle, wt_snap) =
        block_on(manager.open_repo_handle(&linked_wt, None)).expect("open linked worktree");
    let wt_fixed = wt_handle.latest_fixed_index_snapshot();
    assert!(wt_handle.is_linked_worktree());
    assert!(wt_fixed.is_linked_worktree);
    assert_ne!(wt_fixed.common_dir_path, wt_fixed.git_dir_path);

    // 篡改 linked worktree 对应 git_dir 中的 commondir 文件指向 repo_b/.git
    let commondir_file = wt_handle.git_dir().join("commondir");
    fs::write(
        &commondir_file,
        format!("{}\n", repo_b.join(".git").display()),
    )
    .expect("tamper linked worktree commondir");

    let wt_fixed_err = block_on(read_raw_diff_for_fixed_snapshot(
        &wt_fixed,
        RawDiffBasis::Unstaged,
        Some("item.txt"),
        &env_state,
        None,
    ))
    .expect_err("common_dir drift must be rejected on fixed snapshot read");
    assert_eq!(wt_fixed_err.code, AppErrorCode::StaleState);

    let wt_diff_err = block_on(read_file_diff_with_env(
        &wt_handle,
        make_diff_request(&wt_snap, "item.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect_err("common_dir drift must be rejected on read_file_diff");
    assert_eq!(wt_diff_err.code, AppErrorCode::StaleState);
}

#[test]
fn read_file_diff_verifies_live_identity_after_last_async_read() {
    use crate::repo_manager::RepoManager;

    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p101-post-async-check");
    let root_a = sandbox.path().join("repo-a");
    let root_b = sandbox.path().join("repo-b");
    let git_store = sandbox.path().join("git-store");
    fs::create_dir_all(&root_a).expect("create repo-a");
    fs::create_dir_all(&root_b).expect("create repo-b");
    fs::create_dir_all(&git_store).expect("create git-store");

    assert_git_ok(&root_a, &["init"]);
    assert_git_ok(&root_a, &["config", "--local", "user.name", "Turret Test"]);
    assert_git_ok(
        &root_a,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&root_a, &["config", "--local", "core.autocrlf", "false"]);
    write_file_rel(&root_a, "doc.txt", b"v1\n");
    assert_git_ok(&root_a, &["add", "doc.txt"]);
    assert_git_ok(&root_a, &["commit", "-m", "init a"]);

    let real_git_a = git_store.join("repo-a.git");
    fs::rename(root_a.join(".git"), &real_git_a).expect("move repo-a .git");
    let pointer_a = format!("gitdir: {}\n", real_git_a.display());
    fs::write(root_a.join(".git"), &pointer_a).expect("write repo-a pointer");

    write_file_rel(&root_a, "doc.txt", b"v1\nv2-staged\n");
    assert_git_ok(&root_a, &["add", "doc.txt"]);
    write_file_rel(&root_a, "doc.txt", b"v1\nv2-staged\nv3-unstaged\n");

    assert_git_ok(&root_b, &["init"]);
    assert_git_ok(&root_b, &["config", "--local", "user.name", "Turret Test"]);
    assert_git_ok(
        &root_b,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    write_file_rel(&root_b, "doc.txt", b"b\n");
    assert_git_ok(&root_b, &["add", "doc.txt"]);
    assert_git_ok(&root_b, &["commit", "-m", "init b"]);
    let pointer_b = format!("gitdir: {}\n", root_b.join(".git").display());

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(&root_a, None)).expect("open repo-a");

    // 1. Staged 缓存未命中路径：在最后一次异步探针（probe_head_state_readonly + probe_live_staged_index_entries）
    //    完成后、返回前触发 `.git` 漂移 -> 必须被最终实时复核拦截并返回 StaleState
    let dot_git_staged = root_a.join(".git");
    let pointer_b_staged = pointer_b.clone();
    let staged_err = block_on(read_file_diff_with_env_internal(
        &handle,
        make_diff_request(&snap, "doc.txt", DiffBasis::Staged, false),
        &env_state,
        Some(Box::new(move || {
            fs::write(&dot_git_staged, &pointer_b_staged)
                .expect("drift .git pointer after last async read in staged diff");
        })),
    ))
    .expect_err("drift after final async read in staged read_file_diff must fail");
    assert_eq!(staged_err.code, AppErrorCode::StaleState);
    assert_eq!(staged_err.latest_state_version, Some(snap.state_version));
    assert_eq!(staged_err.latest_index_version, Some(snap.index_version));

    // 2. Unstaged 缓存未命中路径：同上，在最后一次异步读取完成后漂移必须返回 StaleState
    fs::write(root_a.join(".git"), &pointer_a).expect("restore repo-a pointer");
    let dot_git_unstaged = root_a.join(".git");
    let pointer_b_unstaged = pointer_b.clone();
    let unstaged_err = block_on(read_file_diff_with_env_internal(
        &handle,
        make_diff_request(&snap, "doc.txt", DiffBasis::Unstaged, false),
        &env_state,
        Some(Box::new(move || {
            fs::write(&dot_git_unstaged, &pointer_b_unstaged)
                .expect("drift .git pointer after last async read in unstaged diff");
        })),
    ))
    .expect_err("drift after final async read in unstaged read_file_diff must fail");
    assert_eq!(unstaged_err.code, AppErrorCode::StaleState);

    // 3. 恢复后首次正常读取写缓存，随后在缓存命中路径返回前漂移 -> 同样必须返回 StaleState
    fs::write(root_a.join(".git"), &pointer_a).expect("restore repo-a pointer");
    let cached_ok = block_on(read_file_diff_with_env(
        &handle,
        make_diff_request(&snap, "doc.txt", DiffBasis::Unstaged, false),
        &env_state,
    ))
    .expect("populate diff cache");
    assert_eq!(cached_ok.kind, DiffKind::Text);

    let dot_git_cached = root_a.join(".git");
    let cached_err = block_on(read_file_diff_with_env_internal(
        &handle,
        make_diff_request(&snap, "doc.txt", DiffBasis::Unstaged, false),
        &env_state,
        Some(Box::new(move || {
            fs::write(&dot_git_cached, &pointer_b)
                .expect("drift .git pointer right before cached return check");
        })),
    ))
    .expect_err("drift before cached return check must fail with StaleState");
    assert_eq!(cached_err.code, AppErrorCode::StaleState);
}

/// 辅助：将测试仓库初始化为显式 `refs/heads/main` 默认分支，避免受宿主 `init.defaultBranch` 影响
fn init_main_branch_fixture_repo(prefix: &str) -> ExclusiveTempDir {
    let dir = init_fixture_repo(prefix);
    assert_git_ok(dir.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
    dir
}

#[test]
fn list_refs_reads_hierarchy_ahead_behind_diverged_fetch_head_unborn_and_detached() {
    use crate::repo_manager::RepoManager;

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());

    // 1. Unborn 空仓库：返回 unborn head_ref、head_oid=None、空分支/标签表、无 FETCH_HEAD，并准确反映工作区脏态
    let unborn_repo = init_main_branch_fixture_repo("turret-reader-11a2-refs-unborn");
    let (unborn_handle, _) =
        block_on(manager.open_repo_handle(unborn_repo.path(), None)).expect("open unborn repo");
    let unborn_refs = block_on(list_refs_with_env(
        &unborn_handle,
        ListRefsRequest {
            repo_id: unborn_handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("list_refs on unborn repo");
    assert_eq!(unborn_refs.head_ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(unborn_refs.head_oid, None);
    assert!(!unborn_refs.dirty);
    assert_eq!(unborn_refs.last_fetch_timestamp_ms, None);
    assert!(unborn_refs.local_branches.is_empty());
    assert!(unborn_refs.remote_branches.is_empty());
    assert!(unborn_refs.tags.is_empty());

    write_file_rel(unborn_repo.path(), "draft.txt", b"dirty worktree\n");
    let unborn_dirty_refs = block_on(list_refs_with_env(
        &unborn_handle,
        ListRefsRequest {
            repo_id: unborn_handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("list_refs on dirty unborn repo");
    assert!(unborn_dirty_refs.dirty);

    // 2. 带裸远端的多层级分支（synced / ahead / diverged / 无上游）、轻量与附注标签、FETCH_HEAD 时间与 Detached HEAD
    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-11a2-refs-full");
    let bare_dir = sandbox.path().join("remote.git");
    let local_a = sandbox.path().join("local-a");
    let local_b = sandbox.path().join("local-b");
    fs::create_dir_all(&bare_dir).expect("create bare remote dir");
    fs::create_dir_all(&local_a).expect("create local-a dir");
    fs::create_dir_all(&local_b).expect("create local-b dir");

    assert_git_ok(&bare_dir, &["init", "--bare"]);
    assert_git_ok(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let bare_str = bare_dir.to_string_lossy().into_owned();

    assert_git_ok(&local_a, &["init"]);
    assert_git_ok(&local_a, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    assert_git_ok(&local_a, &["config", "--local", "user.name", "Turret Test"]);
    assert_git_ok(
        &local_a,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&local_a, &["config", "--local", "core.autocrlf", "false"]);
    assert_git_ok(&local_a, &["remote", "add", "origin", &bare_str]);

    write_file_rel(&local_a, "README.md", b"# Turret Refs\n");
    assert_git_ok(&local_a, &["add", "README.md"]);
    assert_git_ok(&local_a, &["commit", "-m", "root commit"]);
    let root_oid = assert_git_ok(&local_a, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    assert_git_ok(&local_a, &["push", "-u", "origin", "main"]);

    // 轻量标签与附注标签均指向 root_oid
    assert_git_ok(&local_a, &["tag", "v1.0.0"]);
    assert_git_ok(
        &local_a,
        &["tag", "-a", "v1.1.0", "-m", "annotated release tag"],
    );

    // 领先分支 `feat/ui/ahead`（领先上游 2 个提交）
    assert_git_ok(&local_a, &["checkout", "-b", "feat/ui/ahead"]);
    assert_git_ok(&local_a, &["push", "-u", "origin", "feat/ui/ahead"]);
    write_file_rel(&local_a, "ahead1.txt", b"ahead 1\n");
    assert_git_ok(&local_a, &["add", "ahead1.txt"]);
    assert_git_ok(&local_a, &["commit", "-m", "ahead commit 1"]);
    write_file_rel(&local_a, "ahead2.txt", b"ahead 2\n");
    assert_git_ok(&local_a, &["add", "ahead2.txt"]);
    assert_git_ok(&local_a, &["commit", "-m", "ahead commit 2"]);

    // 分叉分支 `feat/sync/diverged`（本地领先 2、远端领先 1 -> diverged=true）
    assert_git_ok(&local_a, &["checkout", "-b", "feat/sync/diverged", "main"]);
    assert_git_ok(&local_a, &["push", "-u", "origin", "feat/sync/diverged"]);

    // 另一本地副本向远端推送 1 个提交制造 behind=1
    assert_git_ok(&local_b, &["init"]);
    assert_git_ok(&local_b, &["config", "--local", "user.name", "Remote Peer"]);
    assert_git_ok(
        &local_b,
        &["config", "--local", "user.email", "peer@turret.local"],
    );
    assert_git_ok(&local_b, &["remote", "add", "origin", &bare_str]);
    assert_git_ok(&local_b, &["fetch", "origin"]);
    assert_git_ok(
        &local_b,
        &[
            "checkout",
            "-b",
            "feat/sync/diverged",
            "origin/feat/sync/diverged",
        ],
    );
    write_file_rel(&local_b, "peer.txt", b"remote peer commit\n");
    assert_git_ok(&local_b, &["add", "peer.txt"]);
    assert_git_ok(&local_b, &["commit", "-m", "remote peer commit"]);
    assert_git_ok(&local_b, &["push", "origin", "feat/sync/diverged"]);

    // local_a 在 `feat/sync/diverged` 本地推进 2 个提交，再执行 fetch 生成 FETCH_HEAD
    write_file_rel(&local_a, "div1.txt", b"div 1\n");
    assert_git_ok(&local_a, &["add", "div1.txt"]);
    assert_git_ok(&local_a, &["commit", "-m", "diverged local 1"]);
    write_file_rel(&local_a, "div2.txt", b"div 2\n");
    assert_git_ok(&local_a, &["add", "div2.txt"]);
    assert_git_ok(&local_a, &["commit", "-m", "diverged local 2"]);

    // 无上游本地分支 `local/no-upstream`
    assert_git_ok(&local_a, &["checkout", "-b", "local/no-upstream", "main"]);
    assert_git_ok(&local_a, &["checkout", "main"]);
    assert_git_ok(&local_a, &["fetch", "origin"]);

    let (handle_a, _) = block_on(manager.open_repo_handle(&local_a, None)).expect("open local-a");
    let refs = block_on(list_refs_with_env(
        &handle_a,
        ListRefsRequest {
            repo_id: handle_a.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("list_refs on full repo");

    assert_eq!(refs.head_ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(refs.head_oid.as_deref(), Some(root_oid.as_str()));
    assert!(!refs.dirty);
    assert!(
        refs.last_fetch_timestamp_ms.is_some_and(|ms| ms > 0),
        "FETCH_HEAD timestamp must be populated after fetch"
    );

    let find_local = |short: &str| {
        refs.local_branches
            .iter()
            .find(|b| b.short_name == short)
            .unwrap_or_else(|| panic!("missing local branch '{short}'"))
    };

    let main_ref = find_local("main");
    assert_eq!(main_ref.full_name, "refs/heads/main");
    assert_eq!(main_ref.kind, RefKind::LocalBranch);
    assert!(main_ref.is_head);
    assert_eq!(
        main_ref.upstream_full_name.as_deref(),
        Some("refs/remotes/origin/main")
    );
    assert_eq!(
        main_ref.ahead_behind,
        Some(RefAheadBehind {
            ahead: 0,
            behind: 0,
            diverged: false,
        })
    );

    let ahead_ref = find_local("feat/ui/ahead");
    assert!(!ahead_ref.is_head);
    assert_eq!(
        ahead_ref.ahead_behind,
        Some(RefAheadBehind {
            ahead: 2,
            behind: 0,
            diverged: false,
        })
    );

    let diverged_ref = find_local("feat/sync/diverged");
    assert!(!diverged_ref.is_head);
    assert_eq!(
        diverged_ref.ahead_behind,
        Some(RefAheadBehind {
            ahead: 2,
            behind: 1,
            diverged: true,
        })
    );

    let no_up_ref = find_local("local/no-upstream");
    assert_eq!(no_up_ref.upstream_full_name, None);
    assert_eq!(no_up_ref.ahead_behind, None);

    // 远端分支校验（层级路径与 remote_name，且不含 origin/HEAD）
    assert!(
        !refs
            .remote_branches
            .iter()
            .any(|r| r.short_name.ends_with("/HEAD")),
        "remote symbolic HEAD ref must be excluded"
    );
    let remote_div = refs
        .remote_branches
        .iter()
        .find(|r| r.short_name == "origin/feat/sync/diverged")
        .expect("origin/feat/sync/diverged must exist");
    assert_eq!(remote_div.kind, RefKind::RemoteBranch);
    assert_eq!(remote_div.remote_name.as_deref(), Some("origin"));

    // 轻量与附注标签的 target_oid 均解析为对应 commit OID
    let light_tag = refs
        .tags
        .iter()
        .find(|t| t.short_name == "v1.0.0")
        .expect("lightweight tag v1.0.0");
    assert_eq!(light_tag.kind, RefKind::Tag);
    assert_eq!(light_tag.target_oid, root_oid);
    let annotated_tag = refs
        .tags
        .iter()
        .find(|t| t.short_name == "v1.1.0")
        .expect("annotated tag v1.1.0");
    assert_eq!(annotated_tag.target_oid, root_oid);

    // 3. Detached HEAD：head_ref 为 None，head_oid 非空，所有本地分支 is_head == false
    assert_git_ok(&local_a, &["checkout", "--detach", &root_oid]);
    let detached_refs = block_on(list_refs_with_env(
        &handle_a,
        ListRefsRequest {
            repo_id: handle_a.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("list_refs on detached HEAD");
    assert_eq!(detached_refs.head_ref, None);
    assert_eq!(detached_refs.head_oid.as_deref(), Some(root_oid.as_str()));
    assert!(detached_refs.local_branches.iter().all(|b| !b.is_head));
}

#[test]
fn list_history_paginates_continuously_with_equal_timestamps_refs_merges_root_and_unborn() {
    use crate::ipc::MAX_HISTORY_PAGE_LIMIT;
    use crate::repo_manager::RepoManager;

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());

    // 1. Unborn 空仓库返回空页而非崩坏
    let unborn_repo = init_main_branch_fixture_repo("turret-reader-11a2-hist-unborn");
    let (unborn_handle, _) =
        block_on(manager.open_repo_handle(unborn_repo.path(), None)).expect("open unborn repo");
    for ref_name in [
        None,
        Some("HEAD".to_string()),
        Some("refs/heads/main".to_string()),
    ] {
        let page = block_on(list_history_with_env(
            &unborn_handle,
            CommitHistoryRequest {
                repo_id: unborn_handle.repo_id().to_string(),
                ref_name: ref_name.clone(),
                cursor: None,
                limit: 20,
                request_id: "hist-unborn".to_string(),
            },
            &env_state,
        ))
        .expect("unborn history must return empty page");
        assert!(page.entries.is_empty());
        assert_eq!(page.next_cursor, None);
        assert!(!page.has_more);
        assert_eq!(page.ref_name, ref_name);
    }

    // 2. 构造含同时间戳、根提交、侧枝提交与合并提交的历史图
    let repo = init_main_branch_fixture_repo("turret-reader-11a2-hist-pages");
    let root = repo.path();

    write_file_rel(root, "base.txt", b"root\n");
    assert_git_ok(root, &["add", "base.txt"]);
    assert_git_ok(root, &["commit", "-m", "c0: root commit"]);
    assert_git_ok(root, &["tag", "v0.1.0"]);

    write_file_rel(root, "main1.txt", b"m1\n");
    assert_git_ok(root, &["add", "main1.txt"]);
    assert_git_ok(root, &["commit", "-m", "c1: main commit 1"]);

    assert_git_ok(root, &["checkout", "-b", "feat/m11"]);
    write_file_rel(root, "feat1.txt", b"f1\n");
    assert_git_ok(root, &["add", "feat1.txt"]);
    assert_git_ok(root, &["commit", "-m", "c2: feat commit 1"]);
    write_file_rel(root, "feat2.txt", b"f2\n");
    assert_git_ok(root, &["add", "feat2.txt"]);
    assert_git_ok(root, &["commit", "-m", "c3: feat commit 2"]);

    assert_git_ok(root, &["checkout", "main"]);
    write_file_rel(root, "main2.txt", b"m2\n");
    assert_git_ok(root, &["add", "main2.txt"]);
    assert_git_ok(root, &["commit", "-m", "c4: main commit 2"]);
    assert_git_ok(
        root,
        &["merge", "--no-ff", "feat/m11", "-m", "c5: merge feat/m11"],
    );
    write_file_rel(root, "main3.txt", b"m3\n");
    assert_git_ok(root, &["add", "main3.txt"]);
    assert_git_ok(root, &["commit", "-m", "c6: tip commit"]);

    let expected_oids: Vec<String> = assert_git_ok(root, &["rev-list", "HEAD"])
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(expected_oids.len(), 7);

    let (handle, _) = block_on(manager.open_repo_handle(root, None)).expect("open hist repo");

    // 边界参数校验
    for bad_limit in [0, MAX_HISTORY_PAGE_LIMIT + 1] {
        let err = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: None,
                cursor: None,
                limit: bad_limit,
                request_id: "hist-bad-limit".to_string(),
            },
            &env_state,
        ))
        .expect_err("out-of-range limit must be rejected");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }

    let bad_ref_err = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: Some("refs/heads/nonexistent-branch".to_string()),
            cursor: None,
            limit: 10,
            request_id: "hist-bad-ref".to_string(),
        },
        &env_state,
    ))
    .expect_err("unknown refName must fail with InvalidInput");
    assert_eq!(bad_ref_err.code, AppErrorCode::InvalidInput);

    // 3. 以 limit=2 跨页连续遍历全部 7 条同时间戳提交（无重复、无遗漏、顺序精确一致）
    let mut collected: Vec<CommitSummaryEntry> = Vec::new();
    let mut cursor: Option<CommitHistoryCursor> = None;
    let mut page_count = 0usize;
    loop {
        page_count += 1;
        let page = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: None,
                cursor: cursor.clone(),
                limit: 2,
                request_id: format!("hist-p-{page_count}"),
            },
            &env_state,
        ))
        .expect("paginated history request must succeed");
        assert!(page.entries.len() <= 2);
        collected.extend(page.entries);
        if page.has_more {
            assert!(page.next_cursor.is_some());
            cursor = page.next_cursor;
        } else {
            assert_eq!(page.next_cursor, None);
            break;
        }
    }
    assert_eq!(page_count, 4);
    let collected_oids: Vec<String> = collected.iter().map(|e| e.oid.clone()).collect();
    assert_eq!(collected_oids, expected_oids);

    // 验证首条 HEAD 徽标、合并提交标记与根提交标记/标签徽标
    assert!(collected[0].is_head);
    assert!(!collected[0].is_root);
    assert!(!collected[0].is_merge);
    assert!(collected[0].ref_badges.iter().any(|b| b == "HEAD -> main"));

    let merge_entry = collected
        .iter()
        .find(|e| e.subject == "c5: merge feat/m11")
        .expect("merge commit must exist");
    assert!(merge_entry.is_merge);
    assert!(!merge_entry.is_root);
    assert_eq!(merge_entry.parent_oids.len(), 2);

    let root_entry = collected.last().expect("root entry must be last");
    assert!(root_entry.is_root);
    assert!(!root_entry.is_merge);
    assert!(root_entry.parent_oids.is_empty());
    assert!(root_entry.ref_badges.iter().any(|b| b == "tag: v0.1.0"));

    // 4. 按非 HEAD 引用 `refs/heads/feat/m11` 浏览历史（不改变 HEAD）
    let feat_page = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: Some("refs/heads/feat/m11".to_string()),
            cursor: None,
            limit: 20,
            request_id: "hist-feat".to_string(),
        },
        &env_state,
    ))
    .expect("feat/m11 history must succeed");
    assert_eq!(feat_page.entries.len(), 4);
    assert!(!feat_page.has_more);
    assert!(feat_page.entries.iter().all(|e| !e.is_head));

    // 5. 翻页期间顶部新增 1 条提交：游标重定位仍保持无重复无遗漏续接后续提交
    let p1 = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: Some("refs/heads/main".to_string()),
            cursor: None,
            limit: 2,
            request_id: "hist-shift-1".to_string(),
        },
        &env_state,
    ))
    .expect("shift page 1");
    assert!(p1.has_more);
    let p1_cursor = p1.next_cursor.expect("shift page 1 cursor");

    write_file_rel(root, "new_top.txt", b"new tip\n");
    assert_git_ok(root, &["add", "new_top.txt"]);
    assert_git_ok(root, &["commit", "-m", "c7: concurrent new tip"]);

    let p2 = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: Some("refs/heads/main".to_string()),
            cursor: Some(p1_cursor),
            limit: 10,
            request_id: "hist-shift-2".to_string(),
        },
        &env_state,
    ))
    .expect("shift page 2 must relocate cursor cleanly");
    assert!(!p2.has_more);
    assert_eq!(p2.entries.len(), 5);
    let resumed_oids: Vec<String> = p2.entries.iter().map(|e| e.oid.clone()).collect();
    assert_eq!(resumed_oids.as_slice(), &expected_oids[2..]);
}

#[test]
fn commit_detail_and_commit_diff_handle_root_normal_and_merge_parent_switching() {
    use crate::repo_manager::RepoManager;

    let repo = init_main_branch_fixture_repo("turret-reader-11a2-commit-detail-diff");
    let root = repo.path();

    // 1. 根提交：含文本、有效 PNG 图片、二进制文件与待重命名文件
    let ihdr_buf = make_ihdr_payload(2, 2);
    let ihdr_slice: &[u8] = &ihdr_buf;
    let idat_slice: &[u8] = &[0x08, 0xD7, 0x63, 0xF8, 0x0F, 0x00, 0x01, 0x01];
    let empty_slice: &[u8] = &[];
    let png_bytes = build_png_with_chunks(&[
        (b"IHDR", ihdr_slice),
        (b"IDAT", idat_slice),
        (b"IEND", empty_slice),
    ]);
    write_file_rel(root, "README.md", b"# Turret\nInitial line\n");
    write_file_rel(root, "shared.txt", b"base shared\n");
    write_file_rel(root, "old_name.txt", b"rename payload\n");
    write_file_rel(root, "icon.png", &png_bytes);
    write_file_rel(root, "blob.bin", &[0x00, 0x01, 0x02, 0x03, 0x00, 0xff]);
    assert_git_ok(root, &["add", "."]);
    assert_git_ok(
        root,
        &["commit", "-m", "root: init repo", "-m", "Root commit body."],
    );
    let root_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    // 2. main 侧提交 C_p1：修改 README.md / shared.txt，并执行纯重命名 old_name.txt -> new_name.txt
    write_file_rel(root, "README.md", b"# Turret\nMain branch update\n");
    write_file_rel(root, "shared.txt", b"main version\n");
    assert_git_ok(root, &["mv", "old_name.txt", "new_name.txt"]);
    assert_git_ok(root, &["add", "."]);
    assert_git_ok(root, &["commit", "-m", "main: update docs and rename"]);
    let p1_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    // 3. 侧枝 feat/side 提交 C_p2：新增 side_only.txt 并修改 shared.txt
    assert_git_ok(root, &["checkout", "-b", "feat/side", &root_oid]);
    write_file_rel(root, "side_only.txt", b"only on side branch\n");
    write_file_rel(root, "shared.txt", b"side version\n");
    assert_git_ok(root, &["add", "."]);
    assert_git_ok(root, &["commit", "-m", "side: add feature file"]);
    let p2_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    // 4. 合并提交 C_merge（手动解决 shared.txt 冲突为第三版本，确保相对 p1 与 p2 均有清晰不同 diff）
    assert_git_ok(root, &["checkout", "main"]);
    let merge_out = run_git_fixture(root, &["merge", "--no-ff", "--no-commit", "feat/side"]);
    assert!(
        !merge_out.status.success(),
        "conflicting shared.txt should pause for manual resolution"
    );
    write_file_rel(root, "shared.txt", b"merged main+side resolution\n");
    assert_git_ok(root, &["add", "shared.txt"]);
    assert_git_ok(
        root,
        &[
            "commit",
            "-m",
            "merge: integrate feat/side",
            "-m",
            "Line 1 of merge body.\nLine 2 of merge body.",
        ],
    );
    let merge_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open repo");

    // A. 根提交详情（对比 EMPTY_TREE）
    let root_detail = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: root_oid.clone(),
            parent_oid: None,
            request_id: "detail-root".to_string(),
        },
        &env_state,
    ))
    .expect("root commit detail");
    assert_eq!(root_detail.commit_oid, root_oid);
    assert_eq!(root_detail.selected_parent_oid, None);
    assert!(root_detail.parent_oids.is_empty());
    assert!(root_detail.parents.is_empty());
    assert_eq!(root_detail.subject, "root: init repo");
    assert_eq!(root_detail.body, "Root commit body.");
    assert_eq!(root_detail.author_name, "Turret Test");
    assert_eq!(root_detail.committer_name, "Turret Test");
    let readme_entry = root_detail
        .files
        .iter()
        .find(|f| f.repo_path == "README.md")
        .expect("README.md in root commit");
    assert_eq!(readme_entry.status, FileChangeStatus::Added);
    assert_eq!(readme_entry.additions, Some(2));
    assert_eq!(readme_entry.deletions, Some(0));
    let bin_entry = root_detail
        .files
        .iter()
        .find(|f| f.repo_path == "blob.bin")
        .expect("blob.bin in root commit");
    assert_eq!(bin_entry.status, FileChangeStatus::Added);
    assert_eq!(bin_entry.additions, None);
    assert_eq!(bin_entry.deletions, None);

    // 根提交显式传 parent_oid 必须拒绝
    let root_bad_parent = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: root_oid.clone(),
            parent_oid: Some(p1_oid.clone()),
            request_id: "detail-root-bad".to_string(),
        },
        &env_state,
    ))
    .expect_err("root commit must reject parent_oid");
    assert_eq!(root_bad_parent.code, AppErrorCode::InvalidInput);

    // B. 合并提交默认详情（对比 Parent 0 = p1_oid）
    let merge_detail_p1 = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: merge_oid.clone(),
            parent_oid: None,
            request_id: "detail-merge-p1".to_string(),
        },
        &env_state,
    ))
    .expect("merge commit detail default p1");
    assert_eq!(
        merge_detail_p1.selected_parent_oid.as_deref(),
        Some(p1_oid.as_str())
    );
    assert_eq!(
        merge_detail_p1.parent_oids,
        vec![p1_oid.clone(), p2_oid.clone()]
    );
    assert_eq!(merge_detail_p1.parents.len(), 2);
    assert_eq!(merge_detail_p1.parents[0].oid, p1_oid);
    assert_eq!(
        merge_detail_p1.parents[0].subject,
        "main: update docs and rename"
    );
    assert_eq!(merge_detail_p1.parents[1].oid, p2_oid);
    assert_eq!(merge_detail_p1.parents[1].subject, "side: add feature file");
    assert_eq!(
        merge_detail_p1.body,
        "Line 1 of merge body.\nLine 2 of merge body."
    );
    assert!(merge_detail_p1
        .files
        .iter()
        .any(|f| f.repo_path == "side_only.txt" && f.status == FileChangeStatus::Added));

    // C. 合并提交切换基准为 Parent 1 = p2_oid
    let merge_detail_p2 = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: merge_oid.clone(),
            parent_oid: Some(p2_oid.clone()),
            request_id: "detail-merge-p2".to_string(),
        },
        &env_state,
    ))
    .expect("merge commit detail p2");
    assert_eq!(
        merge_detail_p2.selected_parent_oid.as_deref(),
        Some(p2_oid.as_str())
    );
    assert!(merge_detail_p2
        .files
        .iter()
        .any(|f| f.repo_path == "README.md" && f.status == FileChangeStatus::Modified));
    assert!(merge_detail_p2
        .files
        .iter()
        .any(|f| f.repo_path == "new_name.txt"
            && f.status == FileChangeStatus::Renamed
            && f.old_path.as_deref() == Some("old_name.txt")));

    // D. 非法 parent_oid 返回 InvalidInput
    let bad_parent_err = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: merge_oid.clone(),
            parent_oid: Some(root_oid.clone()),
            request_id: "detail-merge-bad-parent".to_string(),
        },
        &env_state,
    ))
    .expect_err("non-parent oid must be rejected");
    assert_eq!(bad_parent_err.code, AppErrorCode::InvalidInput);

    // E. Commit Diff（read_file_diff_with_env）：根提交文本、图片、二进制，普通提交纯重命名，合并提交双 Parent 切换
    let make_commit_diff_req = |path: &str, commit: &str, parent: Option<&str>| DiffRequest {
        repo_id: handle.repo_id().to_string(),
        repo_path: path.to_string(),
        basis: DiffBasis::Commit,
        ignore_whitespace: false,
        state_version: snap.state_version,
        index_version: snap.index_version,
        request_id: Some(format!("cdiff-{path}")),
        hunk_index: None,
        chunk_index: None,
        commit_oid: Some(commit.to_string()),
        parent_oid: parent.map(ToString::to_string),
    };

    let root_readme_diff = block_on(read_file_diff_with_env(
        &handle,
        make_commit_diff_req("README.md", &root_oid, None),
        &env_state,
    ))
    .expect("root commit README.md diff");
    assert_eq!(root_readme_diff.basis, DiffBasis::Commit);
    assert_eq!(root_readme_diff.kind, DiffKind::Text);
    assert_eq!(
        root_readme_diff.commit_oid.as_deref(),
        Some(root_oid.as_str())
    );
    assert_eq!(root_readme_diff.parent_oid, None);
    assert_eq!(root_readme_diff.old_mode, None);
    assert_eq!(root_readme_diff.new_mode.as_deref(), Some("100644"));
    assert_eq!(root_readme_diff.lines.len(), 2);
    assert!(root_readme_diff
        .lines
        .iter()
        .all(|l| l.kind == DiffLineKind::Addition));

    let root_img_diff = block_on(read_file_diff_with_env(
        &handle,
        make_commit_diff_req("icon.png", &root_oid, None),
        &env_state,
    ))
    .expect("root commit image diff");
    assert_eq!(root_img_diff.kind, DiffKind::Image);
    let img_meta = root_img_diff.image_diff.expect("image diff metadata");
    assert!(img_meta.old_side.is_none());
    let new_img = img_meta.new_side.expect("new image side");
    assert_eq!(new_img.width, 2);
    assert_eq!(new_img.height, 2);
    assert!(new_img.preview_handle.is_some());

    let root_bin_diff = block_on(read_file_diff_with_env(
        &handle,
        make_commit_diff_req("blob.bin", &root_oid, None),
        &env_state,
    ))
    .expect("root commit binary diff");
    assert_eq!(root_bin_diff.kind, DiffKind::Binary);
    assert!(root_bin_diff.summary_only);

    let rename_diff = block_on(read_file_diff_with_env(
        &handle,
        make_commit_diff_req("new_name.txt", &p1_oid, None),
        &env_state,
    ))
    .expect("pure rename commit diff");
    assert_eq!(rename_diff.kind, DiffKind::RenameOnly);
    assert_eq!(rename_diff.old_path.as_deref(), Some("old_name.txt"));
    assert_eq!(rename_diff.new_path.as_deref(), Some("new_name.txt"));
    assert_eq!(rename_diff.parent_oid.as_deref(), Some(root_oid.as_str()));

    let merge_diff_vs_p1 = block_on(read_file_diff_with_env(
        &handle,
        make_commit_diff_req("shared.txt", &merge_oid, Some(&p1_oid)),
        &env_state,
    ))
    .expect("merge commit diff vs p1");
    let merge_diff_vs_p2 = block_on(read_file_diff_with_env(
        &handle,
        make_commit_diff_req("shared.txt", &merge_oid, Some(&p2_oid)),
        &env_state,
    ))
    .expect("merge commit diff vs p2");

    assert_eq!(
        merge_diff_vs_p1.parent_oid.as_deref(),
        Some(p1_oid.as_str())
    );
    assert_eq!(
        merge_diff_vs_p2.parent_oid.as_deref(),
        Some(p2_oid.as_str())
    );
    assert_ne!(
        merge_diff_vs_p1.source_fingerprint,
        merge_diff_vs_p2.source_fingerprint
    );
    assert!(merge_diff_vs_p1
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Deletion && l.content == "main version"));
    assert!(merge_diff_vs_p2
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Deletion && l.content == "side version"));
    assert!(merge_diff_vs_p1
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Addition && l.content == "merged main+side resolution"));

    // F. P2-02：以独立原生 `git diff-tree` 结果为真值，精确核对根提交与合并提交两个 Parent 的完整文件集合、
    //    状态、新旧路径（杜绝并集误绿），并逐项回放对应 Commit Diff 验证全部成功一致
    let normalize_detail_files = |files: &[CommitFileEntry]| {
        let mut v: Vec<(String, FileChangeStatus, Option<String>)> = files
            .iter()
            .map(|f| (f.repo_path.clone(), f.status, f.old_path.clone()))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
        v
    };

    let expected_root_files = collect_independent_diff_tree_truth(root, EMPTY_TREE_OID, &root_oid);
    assert_eq!(
        normalize_detail_files(&root_detail.files),
        expected_root_files,
        "root commit detail files must exactly match independent git diff-tree"
    );

    let expected_merge_p1_files = collect_independent_diff_tree_truth(root, &p1_oid, &merge_oid);
    assert_eq!(
        normalize_detail_files(&merge_detail_p1.files),
        expected_merge_p1_files,
        "merge commit detail vs parent 1 must exactly match independent git diff-tree"
    );
    assert!(
        !merge_detail_p1
            .files
            .iter()
            .any(|f| f.repo_path == "new_name.txt"),
        "parent 1 file list must not leak parent 2-only changes"
    );

    let expected_merge_p2_files = collect_independent_diff_tree_truth(root, &p2_oid, &merge_oid);
    assert_eq!(
        normalize_detail_files(&merge_detail_p2.files),
        expected_merge_p2_files,
        "merge commit detail vs parent 2 must exactly match independent git diff-tree"
    );
    assert!(
        !merge_detail_p2
            .files
            .iter()
            .any(|f| f.repo_path == "side_only.txt"),
        "parent 2 file list must not leak parent 1-only changes"
    );

    for detail in [&root_detail, &merge_detail_p1, &merge_detail_p2] {
        for file in &detail.files {
            let replayed = block_on(read_file_diff_with_env(
                &handle,
                make_commit_diff_req(
                    &file.repo_path,
                    &detail.commit_oid,
                    detail.selected_parent_oid.as_deref(),
                ),
                &env_state,
            ))
            .unwrap_or_else(|err| {
                panic!(
                    "replaying commit diff failed for '{}' (commit={}, parent={:?}): {:?}",
                    file.repo_path, detail.commit_oid, detail.selected_parent_oid, err
                )
            });
            assert_eq!(replayed.basis, DiffBasis::Commit);
            assert_eq!(
                replayed.commit_oid.as_deref(),
                Some(detail.commit_oid.as_str())
            );
            assert_eq!(replayed.parent_oid, detail.selected_parent_oid);
            assert_eq!(replayed.repo_path, file.repo_path);
            if file.status == FileChangeStatus::Renamed {
                assert_eq!(replayed.old_path, file.old_path);
                assert_eq!(replayed.new_path.as_deref(), Some(file.repo_path.as_str()));
            }
        }
    }
}

#[test]
fn amend_baseline_covers_unborn_root_normal_merge_pushed_unpushed_and_detached() {
    use crate::repo_manager::RepoManager;

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());

    // 1. Unborn HEAD 必须返回明确 InvalidInput 错误
    let unborn_repo = init_main_branch_fixture_repo("turret-reader-11a2-amend-unborn");
    let (unborn_handle, _) =
        block_on(manager.open_repo_handle(unborn_repo.path(), None)).expect("open unborn repo");
    let unborn_err = block_on(get_amend_baseline_with_env(
        &unborn_handle,
        AmendBaselineRequest {
            repo_id: unborn_handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect_err("unborn HEAD amend baseline must fail");
    assert_eq!(unborn_err.code, AppErrorCode::InvalidInput);

    // 2. 根提交、普通提交（已推送 / 未推送）、合并提交、Detached HEAD 与进行中冲突态
    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-11a2-amend-full");
    let bare_dir = sandbox.path().join("origin.git");
    let work_dir = sandbox.path().join("work");
    fs::create_dir_all(&bare_dir).expect("create bare dir");
    fs::create_dir_all(&work_dir).expect("create work dir");

    assert_git_ok(&bare_dir, &["init", "--bare"]);
    assert_git_ok(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let bare_str = bare_dir.to_string_lossy().into_owned();

    assert_git_ok(&work_dir, &["init"]);
    assert_git_ok(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    assert_git_ok(
        &work_dir,
        &["config", "--local", "user.name", "Turret Test"],
    );
    assert_git_ok(
        &work_dir,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&work_dir, &["config", "--local", "core.autocrlf", "false"]);
    assert_git_ok(&work_dir, &["remote", "add", "origin", &bare_str]);

    // 根提交（尚未推送，无上游）
    write_file_rel(&work_dir, "a.txt", b"root\n");
    assert_git_ok(&work_dir, &["add", "a.txt"]);
    assert_git_ok(
        &work_dir,
        &["commit", "-m", "root subject", "-m", "root body line"],
    );
    let root_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let (handle, _) = block_on(manager.open_repo_handle(&work_dir, None)).expect("open work repo");
    let root_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("root amend baseline");
    assert_eq!(root_base.head_oid, root_oid);
    assert!(root_base.parent_oids.is_empty());
    assert_eq!(root_base.subject, "root subject");
    assert_eq!(root_base.body, "root body line");
    assert!(root_base.is_root_commit);
    assert!(!root_base.is_merge_commit);
    assert!(!root_base.is_pushed_to_upstream);
    assert_eq!(root_base.upstream_ref, None);
    assert!(root_base.can_amend_message_only);

    // 推送根提交并建立上游跟踪，再新增 1 条普通提交（先未推送、再推送）
    assert_git_ok(&work_dir, &["push", "-u", "origin", "main"]);
    write_file_rel(&work_dir, "b.txt", b"second\n");
    assert_git_ok(&work_dir, &["add", "b.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "second commit"]);
    let second_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let unpushed_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("unpushed normal amend baseline");
    assert_eq!(unpushed_base.head_oid, second_oid);
    assert_eq!(unpushed_base.parent_oids, vec![root_oid.clone()]);
    assert!(!unpushed_base.is_root_commit);
    assert!(!unpushed_base.is_merge_commit);
    assert!(!unpushed_base.is_pushed_to_upstream);
    assert_eq!(
        unpushed_base.upstream_ref.as_deref(),
        Some("refs/remotes/origin/main")
    );
    assert!(unpushed_base.can_amend_message_only);

    assert_git_ok(&work_dir, &["push", "origin", "main"]);
    let pushed_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("pushed normal amend baseline");
    assert!(pushed_base.is_pushed_to_upstream);
    assert_eq!(
        pushed_base.upstream_ref.as_deref(),
        Some("refs/remotes/origin/main")
    );

    // 合并提交（未推送）
    assert_git_ok(&work_dir, &["checkout", "-b", "feat/merge-test", &root_oid]);
    write_file_rel(&work_dir, "c.txt", b"branch c\n");
    assert_git_ok(&work_dir, &["add", "c.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "branch c"]);
    assert_git_ok(&work_dir, &["checkout", "main"]);
    assert_git_ok(
        &work_dir,
        &[
            "merge",
            "--no-ff",
            "feat/merge-test",
            "-m",
            "merge feat/merge-test",
            "-m",
            "Merge details.",
        ],
    );

    let merge_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("merge amend baseline");
    assert!(!merge_base.is_root_commit);
    assert!(merge_base.is_merge_commit);
    assert_eq!(merge_base.parent_oids.len(), 2);
    assert!(!merge_base.is_pushed_to_upstream);
    assert_eq!(merge_base.subject, "merge feat/merge-test");
    assert_eq!(merge_base.body, "Merge details.");
    assert!(merge_base.can_amend_message_only);

    // Detached HEAD：无上游，is_pushed_to_upstream=false，可 amend
    assert_git_ok(&work_dir, &["checkout", "--detach", "HEAD"]);
    let detached_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("detached amend baseline");
    assert_eq!(detached_base.upstream_ref, None);
    assert!(!detached_base.is_pushed_to_upstream);
    assert!(detached_base.can_amend_message_only);

    // 进行中合并冲突：can_amend_message_only 必须为 false
    assert_git_ok(&work_dir, &["checkout", "main"]);
    write_file_rel(&work_dir, "conflict.txt", b"main side\n");
    assert_git_ok(&work_dir, &["add", "conflict.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "main conflict side"]);

    assert_git_ok(&work_dir, &["checkout", "-b", "feat/conflict", &root_oid]);
    write_file_rel(&work_dir, "conflict.txt", b"feat side\n");
    assert_git_ok(&work_dir, &["add", "conflict.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "feat conflict side"]);

    assert_git_ok(&work_dir, &["checkout", "main"]);
    let conflict_merge = run_git_fixture(&work_dir, &["merge", "feat/conflict"]);
    assert!(!conflict_merge.status.success());

    let conflict_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline during merge conflict");
    assert!(!conflict_base.can_amend_message_only);
}

// ========================================================================
// 11A.2 R2 回归测试：P1-07 / P1-11 / P1-12 / P1-13 / P1-14 / P1-15 / P1-16 / P1-17 / P2-02 / P2-05 / P2-06
// ========================================================================

/// 辅助：携带标准输入字节执行隔离 Git 测试命令（用于跨平台 `git mktree -z` / `git commit-tree` 等）
fn run_git_fixture_with_stdin(
    dir: &Path,
    args: &[&str],
    stdin_bytes: &[u8],
) -> std::process::Output {
    use std::io::Write;
    let mut cmd = Command::new(platform::default_git_program(platform::current_platform()));
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform::strip_inherited_git_env(&mut cmd);
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", isolated_global_config_path())
        .env("GIT_AUTHOR_NAME", "Turret Test")
        .env("GIT_AUTHOR_EMAIL", "test@turret.local")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Turret Test")
        .env("GIT_COMMITTER_EMAIL", "test@turret.local")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    let mut child = cmd.spawn().expect("spawn fixture git command with stdin");
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(stdin_bytes)
            .expect("write fixture git stdin bytes");
    }
    child
        .wait_with_output()
        .expect("wait fixture git command with stdin")
}

/// 辅助：直接运行独立原始 `git diff-tree -r -M -z --no-commit-id --raw --no-abbrev` 作为 P2-02 真值
fn collect_independent_diff_tree_truth(
    repo_root: &Path,
    base_oid: &str,
    commit_oid: &str,
) -> Vec<(String, FileChangeStatus, Option<String>)> {
    let out = run_git_fixture(
        repo_root,
        &[
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "-r",
            "-M",
            "-z",
            "--no-commit-id",
            "--raw",
            "--no-abbrev",
            base_oid,
            commit_oid,
        ],
    );
    assert!(
        out.status.success(),
        "independent git diff-tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parts: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
    let mut truth = Vec::new();
    let mut idx = 0usize;
    while idx < parts.len() {
        let meta = parts[idx];
        idx += 1;
        if meta.is_empty() || !meta.starts_with(b":") {
            continue;
        }
        let meta_str = std::str::from_utf8(&meta[1..]).expect("diff-tree meta utf-8");
        let mut cols = meta_str.split_ascii_whitespace();
        let _old_mode = cols.next().expect("old mode");
        let _new_mode = cols.next().expect("new mode");
        let _old_oid = cols.next().expect("old oid");
        let _new_oid = cols.next().expect("new oid");
        let status_tok = cols.next().expect("status");
        let status_code = status_tok.as_bytes()[0];
        let status = match status_code {
            b'A' => FileChangeStatus::Added,
            b'M' => FileChangeStatus::Modified,
            b'D' => FileChangeStatus::Deleted,
            b'R' => FileChangeStatus::Renamed,
            b'C' => FileChangeStatus::Copied,
            b'T' => FileChangeStatus::TypeChanged,
            b'U' => FileChangeStatus::Conflicted,
            other => panic!("unexpected diff-tree status byte: 0x{other:02x}"),
        };
        if matches!(status_code, b'R' | b'C') {
            let old_p = encode_repo_path_bytes(parts[idx]);
            let new_p = encode_repo_path_bytes(parts[idx + 1]);
            idx += 2;
            truth.push((new_p, status, Some(old_p)));
        } else {
            let path = encode_repo_path_bytes(parts[idx]);
            idx += 1;
            truth.push((path, status, None));
        }
    }
    truth.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    truth
}

#[test]
fn p1_07_image_preview_binds_session_generation_and_rejects_after_close_or_reopen() {
    use crate::repo_manager::RepoManager;

    let repo = init_main_branch_fixture_repo("turret-reader-p107-session-preview");
    let root = repo.path();

    let ihdr_buf = make_ihdr_payload(3, 3);
    let ihdr_slice: &[u8] = &ihdr_buf;
    let idat_slice: &[u8] = &[0x08, 0xD7, 0x63, 0xF8, 0x0F, 0x00, 0x01, 0x01];
    let empty_slice: &[u8] = &[];
    let png_bytes = build_png_with_chunks(&[
        (b"IHDR", ihdr_slice),
        (b"IDAT", idat_slice),
        (b"IEND", empty_slice),
    ]);
    write_file_rel(root, "logo.png", &png_bytes);
    assert_git_ok(root, &["add", "logo.png"]);
    assert_git_ok(root, &["commit", "-m", "add png"]);
    let head_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let env_state = EnvFixState::new();
    let manager = Arc::new(RepoManager::new(env_state.clone()));
    let (handle1, snap1) =
        block_on(manager.open_repo_handle(root, None)).expect("open repo session 1");
    let gen1 = handle1.session_generation();
    assert!(handle1.is_session_active());
    assert!(!handle1.is_closed());

    let make_commit_img_req = |snap: &RepoSnapshot| DiffRequest {
        repo_id: snap.repo_id.clone(),
        repo_path: "logo.png".to_string(),
        basis: DiffBasis::Commit,
        ignore_whitespace: false,
        state_version: snap.state_version,
        index_version: snap.index_version,
        request_id: Some("p107-commit-img".to_string()),
        hunk_index: None,
        chunk_index: None,
        commit_oid: Some(head_oid.clone()),
        parent_oid: None,
    };

    // 1. 在途 Commit 图片 Diff 期间关仓（Arc<RepoHandle> 仍被当前读取持有）：
    //    必须拒绝签发新预览句柄并返回 StaleState
    let mgr_for_close = Arc::clone(&manager);
    let id_for_close = handle1.repo_id().to_string();
    let mid_close_err = block_on(read_file_diff_with_env_internal(
        &handle1,
        make_commit_img_req(&snap1),
        &env_state,
        Some(Box::new(move || {
            let _ = mgr_for_close.close_repo(&id_for_close);
        })),
    ))
    .expect_err("in-flight commit image diff closed mid-flight must return StaleState");
    assert_eq!(mid_close_err.code, AppErrorCode::StaleState);
    assert!(handle1.is_closed());
    assert!(!handle1.is_session_active());

    // 对已关闭的句柄继续调用 read_file_diff 同样必须被拒绝
    let after_close_err = block_on(read_file_diff_with_env(
        &handle1,
        make_commit_img_req(&snap1),
        &env_state,
    ))
    .expect_err("closed handle must not serve commit image diff");
    assert_eq!(after_close_err.code, AppErrorCode::StaleState);

    // 2. 重开同仓进入新会话代次 gen2，签发预览句柄后再关仓（同时保持 handle2 存活以模拟旧 watch 仍未 Drop）：
    //    解析端不得退回旧 watch 版本，必须立即拒绝旧会话句柄
    let (handle2, snap2) =
        block_on(manager.open_repo_handle(root, None)).expect("reopen repo session 2");
    let gen2 = handle2.session_generation();
    assert!(gen2 > gen1, "reopened session must advance generation");

    let diff2 = block_on(read_file_diff_with_env(
        &handle2,
        make_commit_img_req(&snap2),
        &env_state,
    ))
    .expect("active session 2 commit image diff must succeed");
    let side2 = diff2
        .image_diff
        .as_ref()
        .and_then(|m| m.new_side.as_ref())
        .expect("new_side metadata");
    let preview_h2 = side2
        .preview_handle
        .as_deref()
        .expect("active session 2 must issue preview_handle");

    assert!(resolve_image_preview_handle(
        preview_h2,
        &snap2.repo_id,
        snap2.state_version,
        snap2.index_version,
    )
    .is_ok());

    // 关仓但刻意保持 `handle2` 不 Drop（watch 通道仍然活着），检验会话关闭标记立即生效
    assert!(manager.close_repo(handle2.repo_id()));
    assert!(handle2.is_closed());
    assert!(!handle2.is_session_active());

    let resolve_closed = resolve_image_preview_handle(
        preview_h2,
        &snap2.repo_id,
        snap2.state_version,
        snap2.index_version,
    )
    .expect_err("closed session preview handle must fail even while RepoHandle Arc is alive");
    assert_eq!(resolve_closed.code, AppErrorCode::StaleState);

    let strict_closed = resolve_image_preview_handle_strict(
        preview_h2,
        &snap2.repo_id,
        DiffBasis::Commit,
        snap2.state_version,
        snap2.index_version,
        "new",
        &side2.fingerprint,
    )
    .expect_err("strict resolve on closed session must return StaleState");
    assert_eq!(strict_closed.code, AppErrorCode::StaleState);
    assert_eq!(
        strict_closed
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("preview_not_found_or_expired")
    );

    // 3. 再次重开进入 gen3：gen2 的旧句柄继续失效，gen3 新签发句柄正常可用
    let (handle3, snap3) =
        block_on(manager.open_repo_handle(root, None)).expect("reopen repo session 3");
    assert!(handle3.session_generation() > gen2);
    assert_eq!(
        resolve_image_preview_handle(
            preview_h2,
            &snap2.repo_id,
            snap2.state_version,
            snap2.index_version,
        )
        .expect_err("superseded generation handle must stay revoked")
        .code,
        AppErrorCode::StaleState
    );

    let diff3 = block_on(read_file_diff_with_env(
        &handle3,
        make_commit_img_req(&snap3),
        &env_state,
    ))
    .expect("active session 3 commit image diff must succeed");
    let side3 = diff3
        .image_diff
        .as_ref()
        .and_then(|m| m.new_side.as_ref())
        .expect("session 3 new_side");
    let preview_h3 = side3
        .preview_handle
        .as_deref()
        .expect("session 3 preview handle");
    let payload3 = resolve_image_preview_handle_strict(
        preview_h3,
        &snap3.repo_id,
        DiffBasis::Commit,
        snap3.state_version,
        snap3.index_version,
        "new",
        &side3.fingerprint,
    )
    .expect("active session 3 preview handle must resolve");
    assert_eq!(payload3.bytes, png_bytes);

    let _ = manager.close_repo(handle3.repo_id());
}

#[test]
fn p1_11_history_cursor_binds_commit_graph_and_rejects_branch_switch_or_merge_drift() {
    use crate::repo_manager::RepoManager;

    let repo = init_main_branch_fixture_repo("turret-reader-p111-cursor-graph");
    let root = repo.path();

    // 构造同时间戳合并图：base -> (m1 -> m2) + (s1 -> s2) -> M（共 6 个提交）
    write_file_rel(root, "base.txt", b"base\n");
    assert_git_ok(root, &["add", "base.txt"]);
    assert_git_ok(root, &["commit", "-m", "base"]);
    let base_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    write_file_rel(root, "m1.txt", b"m1\n");
    assert_git_ok(root, &["add", "m1.txt"]);
    assert_git_ok(root, &["commit", "-m", "m1"]);
    write_file_rel(root, "m2.txt", b"m2\n");
    assert_git_ok(root, &["add", "m2.txt"]);
    assert_git_ok(root, &["commit", "-m", "m2"]);

    assert_git_ok(root, &["checkout", "-b", "side", &base_oid]);
    write_file_rel(root, "s1.txt", b"s1\n");
    assert_git_ok(root, &["add", "s1.txt"]);
    assert_git_ok(root, &["commit", "-m", "s1"]);
    write_file_rel(root, "s2.txt", b"s2\n");
    assert_git_ok(root, &["add", "s2.txt"]);
    assert_git_ok(root, &["commit", "-m", "s2"]);

    assert_git_ok(root, &["checkout", "main"]);
    assert_git_ok(root, &["merge", "--no-ff", "side", "-m", "M: merge side"]);
    let merge_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();
    assert_git_ok(root, &["branch", "full-merge-backup", &merge_oid]);

    let expected_full: Vec<String> = assert_git_ok(root, &["rev-list", "HEAD"])
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(expected_full.len(), 6);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, _) = block_on(manager.open_repo_handle(root, None)).expect("open p111 repo");

    // 1. 翻页期间切到仍包含游标提交但缺失合并另一侧的分支 -> 必须返回 StaleState，不得静默丢侧枝提交
    let p1_head = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: None,
            cursor: None,
            limit: 3,
            request_id: "p111-head-p1".to_string(),
        },
        &env_state,
    ))
    .expect("head page 1");
    assert!(p1_head.has_more);
    let p1_head_cursor = p1_head.next_cursor.expect("head page 1 cursor");
    // 在游标末条提交上创建并切到新分支：该分支仍包含 cursor.last_oid，但原合并图未读侧枝已不可达
    assert_git_ok(
        root,
        &["checkout", "-b", "switch-target", &p1_head_cursor.last_oid],
    );
    let branch_switch_err = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: None,
            cursor: Some(p1_head_cursor),
            limit: 3,
            request_id: "p111-head-p2-switched".to_string(),
        },
        &env_state,
    ))
    .expect_err("branch switch during HEAD pagination must return StaleState");
    assert_eq!(branch_switch_err.code, AppErrorCode::StaleState);

    // 2. 按显式 refName 分页期间，该引用非快进回退至游标提交（丢弃合并另一侧分支）-> 必须返回 StaleState
    assert_git_ok(root, &["checkout", "main"]);
    let p1_named = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: Some("refs/heads/main".to_string()),
            cursor: None,
            limit: 3,
            request_id: "p111-named-p1".to_string(),
        },
        &env_state,
    ))
    .expect("named ref page 1");
    let p1_named_cursor = p1_named.next_cursor.expect("named ref page 1 cursor");
    assert_git_ok(root, &["reset", "--hard", &p1_named_cursor.last_oid]);

    let merge_drift_err = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: Some("refs/heads/main".to_string()),
            cursor: Some(p1_named_cursor),
            limit: 3,
            request_id: "p111-named-p2-drifted".to_string(),
        },
        &env_state,
    ))
    .expect_err("non-fast-forward merge side-branch drift must return StaleState");
    assert_eq!(merge_drift_err.code, AppErrorCode::StaleState);

    // 3. 未经首次查询锚定的伪造/过期游标 -> 无法证明提交图连续，必须返回 StaleState
    let forged_err = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: Some("refs/heads/full-merge-backup".to_string()),
            cursor: Some(CommitHistoryCursor {
                last_oid: base_oid,
                last_committer_timestamp_sec: 1_700_000_000,
                offset: 1,
            }),
            limit: 3,
            request_id: "p111-forged".to_string(),
        },
        &env_state,
    ))
    .expect_err("unanchored cursor must return StaleState");
    assert_eq!(forged_err.code, AppErrorCode::StaleState);

    // 4. 固定提交图下同时间戳全量分页仍 100% 无重复无遗漏
    let mut cursor = None;
    let mut seen = Vec::new();
    loop {
        let page = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: Some("refs/heads/full-merge-backup".to_string()),
                cursor: cursor.clone(),
                limit: 2,
                request_id: "p111-stable".to_string(),
            },
            &env_state,
        ))
        .expect("fixed graph pagination must succeed");
        seen.extend(page.entries.into_iter().map(|e| e.oid));
        if !page.has_more {
            break;
        }
        cursor = page.next_cursor;
    }
    assert_eq!(seen, expected_full);
}

#[test]
fn p1_12_list_refs_and_amend_baseline_keep_versions_consistent_and_handle_mid_read_drift() {
    use crate::repo_manager::RepoManager;
    use std::sync::atomic::AtomicBool;

    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p112-consistency");
    let bare_dir = sandbox.path().join("origin.git");
    let work_dir = sandbox.path().join("work");
    fs::create_dir_all(&bare_dir).expect("create bare dir");
    fs::create_dir_all(&work_dir).expect("create work dir");

    assert_git_ok(&bare_dir, &["init", "--bare"]);
    assert_git_ok(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let bare_str = bare_dir.to_string_lossy().into_owned();

    assert_git_ok(&work_dir, &["init"]);
    assert_git_ok(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    assert_git_ok(
        &work_dir,
        &["config", "--local", "user.name", "Turret Test"],
    );
    assert_git_ok(
        &work_dir,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&work_dir, &["config", "--local", "core.autocrlf", "false"]);
    assert_git_ok(&work_dir, &["remote", "add", "origin", &bare_str]);

    write_file_rel(&work_dir, "a.txt", b"c1\n");
    assert_git_ok(&work_dir, &["add", "a.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "c1"]);
    assert_git_ok(&work_dir, &["push", "-u", "origin", "main"]);

    // 构造无远端上游的分支 `local-only`
    assert_git_ok(&work_dir, &["checkout", "-b", "local-only"]);
    write_file_rel(&work_dir, "local.txt", b"local branch\n");
    assert_git_ok(&work_dir, &["add", "local.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "local only commit"]);
    let local_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();
    assert_git_ok(&work_dir, &["checkout", "main"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap1) =
        block_on(manager.open_repo_handle(&work_dir, None)).expect("open work repo");

    // 1. 外部新增提交后不手动刷新，list_refs 与 get_amend_baseline 必须推进版本号而非返回旧版本配新 HEAD
    write_file_rel(&work_dir, "a.txt", b"c1\nc2\n");
    assert_git_ok(&work_dir, &["add", "a.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "c2"]);
    let c2_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let refs_c2 = block_on(list_refs_with_env(
        &handle,
        ListRefsRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("list_refs after external commit");
    assert_eq!(refs_c2.head_oid.as_deref(), Some(c2_oid.as_str()));
    assert!(
        refs_c2.state_version > snap1.state_version,
        "list_refs must advance state_version instead of returning stale version with new HEAD"
    );
    assert_eq!(
        refs_c2.state_version,
        handle.latest_snapshot().state_version
    );

    write_file_rel(&work_dir, "a.txt", b"c1\nc2\nc3\n");
    assert_git_ok(&work_dir, &["add", "a.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "c3"]);
    assert_git_ok(&work_dir, &["push", "origin", "main"]);
    let c3_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let base_c3 = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline after external commit");
    assert_eq!(base_c3.head_oid, c3_oid);
    assert!(base_c3.state_version > refs_c2.state_version);
    assert!(base_c3.index_version > snap1.index_version);
    assert_eq!(
        (base_c3.state_version, base_c3.index_version),
        handle.current_versions()
    );
    assert!(base_c3.is_pushed_to_upstream);

    // 2. 读中单次 checkout 漂移：安全重读并返回新分支一致状态，绝不返回旧 HEAD 配新分支上游
    let fired = Arc::new(AtomicBool::new(false));
    let fired_clone = Arc::clone(&fired);
    let dir_for_once = work_dir.clone();
    let once_hook: MidReadAttemptHook = Arc::new(move |attempt| {
        if attempt == 0 && !fired_clone.swap(true, Ordering::SeqCst) {
            assert_git_ok(&dir_for_once, &["checkout", "local-only"]);
        }
    });
    let retried_base = block_on(get_amend_baseline_with_env_internal(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
        Some(once_hook),
    ))
    .expect("single mid-read checkout should safely re-read consistent state");
    assert!(fired.load(Ordering::SeqCst));
    assert_eq!(retried_base.head_oid, local_oid);
    assert_eq!(retried_base.upstream_ref, None);
    assert!(!retried_base.is_pushed_to_upstream);
    assert!(retried_base.state_version > base_c3.state_version);
    assert_eq!(
        (retried_base.state_version, retried_base.index_version),
        handle.current_versions()
    );

    // 3. 持续读中 checkout 漂移超过重试上限 -> 明确返回 StaleState
    let dir_for_loop_refs = work_dir.clone();
    let loop_hook_refs: MidReadAttemptHook = Arc::new(move |attempt| {
        let target = if attempt % 2 == 0 {
            "main"
        } else {
            "local-only"
        };
        assert_git_ok(&dir_for_loop_refs, &["checkout", target]);
    });
    let refs_stale_err = block_on(list_refs_with_env_internal(
        &handle,
        ListRefsRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
        Some(loop_hook_refs),
    ))
    .expect_err("persistent mid-read checkout during list_refs must return StaleState");
    assert_eq!(refs_stale_err.code, AppErrorCode::StaleState);

    assert_git_ok(&work_dir, &["checkout", "local-only"]);
    let dir_for_loop_amend = work_dir.clone();
    let loop_hook_amend: MidReadAttemptHook = Arc::new(move |attempt| {
        let target = if attempt % 2 == 0 {
            "main"
        } else {
            "local-only"
        };
        assert_git_ok(&dir_for_loop_amend, &["checkout", target]);
    });
    let amend_stale_err = block_on(get_amend_baseline_with_env_internal(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
        Some(loop_hook_amend),
    ))
    .expect_err("persistent mid-read checkout during get_amend_baseline must return StaleState");
    assert_eq!(amend_stale_err.code, AppErrorCode::StaleState);
}

#[test]
fn p1_13_commit_diff_enforces_unified_version_and_head_consistency() {
    use crate::repo_manager::RepoManager;

    let repo = init_main_branch_fixture_repo("turret-reader-p113-commit-diff-ver");
    let root = repo.path();

    write_file_rel(root, "app.txt", b"v1\n");
    assert_git_ok(root, &["add", "app.txt"]);
    assert_git_ok(root, &["commit", "-m", "commit v1"]);

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap1) = block_on(manager.open_repo_handle(root, None)).expect("open p113 repo");

    // 外部推进 HEAD 至 v2（先不刷新 handle）
    write_file_rel(root, "app.txt", b"v1\nv2\n");
    assert_git_ok(root, &["add", "app.txt"]);
    assert_git_ok(root, &["commit", "-m", "commit v2"]);
    let c2_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let make_head_diff_req = |state_ver: u64, index_ver: u64| DiffRequest {
        repo_id: handle.repo_id().to_string(),
        repo_path: "app.txt".to_string(),
        basis: DiffBasis::Commit,
        ignore_whitespace: false,
        state_version: state_ver,
        index_version: index_ver,
        request_id: Some("p113-head".to_string()),
        hunk_index: None,
        chunk_index: None,
        commit_oid: Some("HEAD".to_string()),
        parent_oid: None,
    };

    // 1. 句柄未刷新但磁盘 HEAD 已推进：旧快照版本请求 commitOid=HEAD 必须返回 StaleState，不得偷读 v2
    let unrefreshed_err = block_on(read_file_diff_with_env(
        &handle,
        make_head_diff_req(snap1.state_version, snap1.index_version),
        &env_state,
    ))
    .expect_err("external HEAD advance before refresh must reject commitOid=HEAD with StaleState");
    assert_eq!(unrefreshed_err.code, AppErrorCode::StaleState);

    // 2. 句柄刷新至 snap2 后，携带旧 state_version 或旧 index_version 的 Commit Diff 均须返回 StaleState
    let snap2 = block_on(handle.refresh_snapshot(None)).expect("refresh to snap2");
    assert!(snap2.state_version > snap1.state_version);
    assert!(snap2.index_version > snap1.index_version);

    let stale_state_err = block_on(read_file_diff_with_env(
        &handle,
        make_head_diff_req(snap1.state_version, snap2.index_version),
        &env_state,
    ))
    .expect_err("stale state_version must be rejected on Commit Diff");
    assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
    assert_eq!(
        stale_state_err.latest_state_version,
        Some(snap2.state_version)
    );

    let stale_index_err = block_on(read_file_diff_with_env(
        &handle,
        make_head_diff_req(snap2.state_version, snap1.index_version),
        &env_state,
    ))
    .expect_err("stale index_version must be rejected on Commit Diff");
    assert_eq!(stale_index_err.code, AppErrorCode::StaleState);
    assert_eq!(
        stale_index_err.latest_index_version,
        Some(snap2.index_version)
    );

    // 3. 版本一致时 commitOid=HEAD 严格绑定解析到 c2_oid 并返回正确差异
    let head_ok = block_on(read_file_diff_with_env(
        &handle,
        make_head_diff_req(snap2.state_version, snap2.index_version),
        &env_state,
    ))
    .expect("matching version commitOid=HEAD must succeed");
    assert_eq!(head_ok.commit_oid.as_deref(), Some(c2_oid.as_str()));
    assert!(head_ok
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Addition && l.content == "v2"));

    // 4. 读中外部推进 HEAD 至 v3（返回前复核拦截）-> 必须返回 StaleState
    let root_for_hook = root.to_path_buf();
    let mid_drift_err = block_on(read_file_diff_with_env_internal(
        &handle,
        make_head_diff_req(snap2.state_version, snap2.index_version),
        &env_state,
        Some(Box::new(move || {
            write_file_rel(&root_for_hook, "app.txt", b"v1\nv2\nv3\n");
            assert_git_ok(&root_for_hook, &["add", "app.txt"]);
            assert_git_ok(&root_for_hook, &["commit", "-m", "commit v3"]);
        })),
    ))
    .expect_err("mid-read HEAD advance during Commit Diff must return StaleState");
    assert_eq!(mid_drift_err.code, AppErrorCode::StaleState);
}

#[test]
fn p1_14_special_paths_with_tab_newline_and_pure_spaces_roundtrip_commit_detail_and_diff() {
    use crate::repo_manager::RepoManager;

    // 1. 编码/解码无损与碰撞免疫校验
    let special_cases: &[(&[u8], &str)] = &[
        (b"tab\tname.txt", "tab line\n"),
        (b"line1\nline2.txt", "newline path line\n"),
        (b" ", "single space path line\n"),
        (b"dir/   ", "nested pure spaces path line\n"),
        (b"gitraw:literal.txt", "literal prefix line\n"),
    ];
    for (raw_path, _) in special_cases {
        let encoded = encode_repo_path_bytes(raw_path);
        assert!(
            !encoded.trim().is_empty() && !encoded.chars().any(char::is_control),
            "encoded repo_path '{encoded}' must satisfy validate_required_token"
        );
        assert_eq!(
            decode_repo_path_bytes(&encoded).expect("decode encoded special path"),
            *raw_path
        );
    }
    assert!(encode_repo_path_bytes(b"tab\tname.txt").starts_with(RAW_PATH_HEX_PREFIX));
    assert!(encode_repo_path_bytes(b"line1\nline2.txt").starts_with(RAW_PATH_HEX_PREFIX));
    assert!(encode_repo_path_bytes(b" ").starts_with(RAW_PATH_HEX_PREFIX));
    assert_eq!(
        encode_repo_path_bytes(b"gitraw:literal.txt"),
        "gitraw:lit:gitraw:literal.txt"
    );

    // 2. 通过跨平台 Git 对象树（`hash-object` + `mktree -z` + `commit-tree`）构造包含 `\t`、`\n`、纯空格路径的真实提交，
    //    无需受宿主工作区文件系统文件名字符限制
    let repo = init_main_branch_fixture_repo("turret-reader-p114-special-paths");
    let root = repo.path();
    write_file_rel(root, "seed.txt", b"seed\n");
    assert_git_ok(root, &["add", "seed.txt"]);
    assert_git_ok(root, &["commit", "-m", "seed"]);

    let hash_blob = |content: &[u8]| -> String {
        let out = run_git_fixture_with_stdin(root, &["hash-object", "-w", "--stdin"], content);
        assert!(
            out.status.success(),
            "hash-object failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let tab_oid = hash_blob(b"tab line\n");
    let nl_oid = hash_blob(b"newline path line\n");
    let space_oid = hash_blob(b"single space path line\n");
    let dir_spaces_oid = hash_blob(b"nested pure spaces path line\n");
    let lit_oid = hash_blob(b"literal prefix line\n");

    // 先建子目录 `dir` 的子树（含纯三空格文件 `"   "`）
    let mut sub_tree_input = Vec::new();
    sub_tree_input.extend_from_slice(format!("100644 blob {dir_spaces_oid}\t   ").as_bytes());
    sub_tree_input.push(0);
    let sub_tree_out = run_git_fixture_with_stdin(root, &["mktree", "-z"], &sub_tree_input);
    assert!(
        sub_tree_out.status.success(),
        "mktree sub failed: {}",
        String::from_utf8_lossy(&sub_tree_out.stderr)
    );
    let dir_tree_oid = String::from_utf8_lossy(&sub_tree_out.stdout)
        .trim()
        .to_string();

    let mut root_tree_input = Vec::new();
    for (mode_type_oid, name_bytes) in [
        (
            format!("100644 blob {tab_oid}"),
            b"tab\tname.txt".as_slice(),
        ),
        (
            format!("100644 blob {nl_oid}"),
            b"line1\nline2.txt".as_slice(),
        ),
        (format!("100644 blob {space_oid}"), b" ".as_slice()),
        (format!("040000 tree {dir_tree_oid}"), b"dir".as_slice()),
        (
            format!("100644 blob {lit_oid}"),
            b"gitraw:literal.txt".as_slice(),
        ),
    ] {
        root_tree_input.extend_from_slice(mode_type_oid.as_bytes());
        root_tree_input.push(b'\t');
        root_tree_input.extend_from_slice(name_bytes);
        root_tree_input.push(0);
    }
    let root_tree_out = run_git_fixture_with_stdin(root, &["mktree", "-z"], &root_tree_input);
    assert!(
        root_tree_out.status.success(),
        "mktree root failed: {}",
        String::from_utf8_lossy(&root_tree_out.stderr)
    );
    let tree_oid = String::from_utf8_lossy(&root_tree_out.stdout)
        .trim()
        .to_string();

    let commit_out = run_git_fixture_with_stdin(
        root,
        &["commit-tree", &tree_oid],
        b"feat: special paths commit\n",
    );
    assert!(
        commit_out.status.success(),
        "commit-tree failed: {}",
        String::from_utf8_lossy(&commit_out.stderr)
    );
    let special_commit_oid = String::from_utf8_lossy(&commit_out.stdout)
        .trim()
        .to_ascii_lowercase();
    assert_git_ok(
        root,
        &[
            "update-ref",
            "refs/heads/special-paths",
            &special_commit_oid,
        ],
    );

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p114 repo");

    let detail = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: special_commit_oid.clone(),
            parent_oid: None,
            request_id: "p114-detail".to_string(),
        },
        &env_state,
    ))
    .expect("get_commit_detail on special paths commit");
    assert_eq!(detail.files.len(), special_cases.len());

    // 逐项回放详情返回的 repo_path 到冻结契约校验与 Commit Diff
    for file in &detail.files {
        let decoded =
            decode_repo_path_bytes(&file.repo_path).expect("lossless decode of detail path");
        let expected_line = special_cases
            .iter()
            .find(|(raw, _)| *raw == decoded.as_slice())
            .map(|(_, content)| content.trim_end_matches('\n'))
            .unwrap_or_else(|| panic!("unexpected decoded path: {decoded:?}"));

        let diff_req = DiffRequest {
            repo_id: handle.repo_id().to_string(),
            repo_path: file.repo_path.clone(),
            basis: DiffBasis::Commit,
            ignore_whitespace: false,
            state_version: snap.state_version,
            index_version: snap.index_version,
            request_id: Some("p114-diff".to_string()),
            hunk_index: None,
            chunk_index: None,
            commit_oid: Some(special_commit_oid.clone()),
            parent_oid: None,
        };
        validate_commit_diff_request(&diff_req)
            .expect("detail repo_path must pass frozen validate_commit_diff_request");

        let diff = block_on(read_file_diff_with_env(&handle, diff_req, &env_state)).unwrap_or_else(
            |err| {
                panic!(
                    "Commit Diff failed for special path '{}' (decoded {:?}): {:?}",
                    file.repo_path, decoded, err
                )
            },
        );
        assert_eq!(diff.kind, DiffKind::Text);
        assert_eq!(diff.repo_path, file.repo_path);
        assert!(
            diff.lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Addition && l.content == expected_line),
            "diff for {:?} missing expected line '{}': {:?}",
            decoded,
            expected_line,
            diff.lines
        );
        assert_eq!(
            diff.new_path.as_deref(),
            Some(String::from_utf8_lossy(&decoded).as_ref())
        );
    }

    // NUL 字节与 `.git` 管理目录即使经 `gitraw:` 十六进制编码依然必须被拒绝
    for forbidden in ["gitraw:610062", "gitraw:2e6769742f48454144"] {
        let err = block_on(read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: handle.repo_id().to_string(),
                repo_path: forbidden.to_string(),
                basis: DiffBasis::Commit,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("p114-bad".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: Some(special_commit_oid.clone()),
                parent_oid: None,
            },
            &env_state,
        ))
        .expect_err("forbidden hex-encoded path must be rejected");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }
}

#[test]
fn p1_15_symlink_rename_commit_diff_matches_commit_detail() {
    use crate::repo_manager::RepoManager;

    let repo = init_main_branch_fixture_repo("turret-reader-p115-symlink-rename");
    let root = repo.path();

    let hash_blob = |content: &[u8]| -> String {
        let out = run_git_fixture_with_stdin(root, &["hash-object", "-w", "--stdin"], content);
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let link_target_oid = hash_blob(b"targets/real_file.txt");
    let long_shared_prefix =
        "targets/shared_prefix_block_0123456789_0123456789_0123456789/second_block_0123456789_0123456789_0123456789/";
    let mod_target_v1_oid = hash_blob(format!("{long_shared_prefix}v1.txt").as_bytes());
    let mod_target_v2_oid = hash_blob(format!("{long_shared_prefix}v2.txt").as_bytes());
    let png_link_v1_oid = hash_blob(b"assets/logo_v1.png");
    let png_link_v2_oid = hash_blob(b"assets/logo_v2.png");

    // 跨平台通过 `git update-index --cacheinfo 120000,...` 写入符号链接条目，无需特权
    assert_git_ok(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{link_target_oid},old_link"),
        ],
    );
    assert_git_ok(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{mod_target_v1_oid},mod_old_link"),
        ],
    );
    assert_git_ok(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{png_link_v1_oid},logo_link.png"),
        ],
    );
    assert_git_ok(root, &["commit", "-m", "c1: add symlinks"]);

    // 提交 2：
    // - old_link -> new_link（R100 纯重命名符号链接）
    // - mod_old_link -> mod_new_link（高相似度改名 + 目标微调）
    // - logo_link.png（符号链接目标变化，绝不可被当作 PNG 图片解析）
    assert_git_ok(root, &["rm", "--cached", "old_link", "mod_old_link"]);
    assert_git_ok(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{link_target_oid},new_link"),
        ],
    );
    assert_git_ok(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{mod_target_v2_oid},mod_new_link"),
        ],
    );
    assert_git_ok(
        root,
        &[
            "update-index",
            "--cacheinfo",
            &format!("120000,{png_link_v2_oid},logo_link.png"),
        ],
    );
    assert_git_ok(root, &["commit", "-m", "c2: rename and update symlinks"]);
    let c2_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open p115 repo");

    let detail = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: c2_oid.clone(),
            parent_oid: None,
            request_id: "p115-detail".to_string(),
        },
        &env_state,
    ))
    .expect("p115 commit detail");

    let pure_link_entry = detail
        .files
        .iter()
        .find(|f| f.repo_path == "new_link")
        .expect("new_link must be present in commit detail");
    assert_eq!(pure_link_entry.status, FileChangeStatus::Renamed);
    assert_eq!(pure_link_entry.old_path.as_deref(), Some("old_link"));

    let make_req = |path: &str| DiffRequest {
        repo_id: handle.repo_id().to_string(),
        repo_path: path.to_string(),
        basis: DiffBasis::Commit,
        ignore_whitespace: false,
        state_version: snap.state_version,
        index_version: snap.index_version,
        request_id: Some(format!("p115-{path}")),
        hunk_index: None,
        chunk_index: None,
        commit_oid: Some(c2_oid.clone()),
        parent_oid: None,
    };

    // 1. R100 符号链接纯重命名必须返回 RenameOnly 且完整保留 120000 模式与新旧双路径，绝不误判为新增
    let pure_rename_diff = block_on(read_file_diff_with_env(
        &handle,
        make_req("new_link"),
        &env_state,
    ))
    .expect("R100 symlink pure rename diff");
    assert_eq!(pure_rename_diff.kind, DiffKind::RenameOnly);
    assert_eq!(pure_rename_diff.old_mode.as_deref(), Some("120000"));
    assert_eq!(pure_rename_diff.new_mode.as_deref(), Some("120000"));
    assert_eq!(pure_rename_diff.old_path.as_deref(), Some("old_link"));
    assert_eq!(pure_rename_diff.new_path.as_deref(), Some("new_link"));
    assert!(pure_rename_diff.lines.is_empty());

    // 2. 改名 + 目标变化的符号链接：Git 对符号链接只做完全相同（R100）的重命名检测，
    //    内容有变化时如实呈现为「删除旧链接 + 新增新链接」，详情与单文件 Diff 必须保持一致，且不得误入图片分支
    let mod_link_entry = detail
        .files
        .iter()
        .find(|f| f.repo_path == "mod_new_link")
        .expect("mod_new_link in detail");
    assert_eq!(mod_link_entry.status, FileChangeStatus::Added);
    assert_eq!(mod_link_entry.old_path, None);
    let mod_old_link_entry = detail
        .files
        .iter()
        .find(|f| f.repo_path == "mod_old_link")
        .expect("mod_old_link in detail");
    assert_eq!(mod_old_link_entry.status, FileChangeStatus::Deleted);
    let mod_new_link_diff = block_on(read_file_diff_with_env(
        &handle,
        make_req("mod_new_link"),
        &env_state,
    ))
    .expect("modified symlink new path diff");
    assert_eq!(mod_new_link_diff.kind, DiffKind::Text);
    assert!(mod_new_link_diff.image_diff.is_none());
    assert_eq!(mod_new_link_diff.new_path.as_deref(), Some("mod_new_link"));
    assert!(mod_new_link_diff
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Addition && l.content.ends_with("v2.txt")));
    assert!(!mod_new_link_diff
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Deletion));
    let mod_old_link_diff = block_on(read_file_diff_with_env(
        &handle,
        make_req("mod_old_link"),
        &env_state,
    ))
    .expect("modified symlink old path diff");
    assert_eq!(mod_old_link_diff.kind, DiffKind::Text);
    assert!(mod_old_link_diff.image_diff.is_none());
    assert!(mod_old_link_diff
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Deletion && l.content.ends_with("v1.txt")));
    assert!(!mod_old_link_diff
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Addition));

    // 3. `.png` 后缀符号链接修改目标文本不得误入图片分支
    let png_link_diff = block_on(read_file_diff_with_env(
        &handle,
        make_req("logo_link.png"),
        &env_state,
    ))
    .expect("symlink named .png diff");
    assert_eq!(png_link_diff.kind, DiffKind::Text);
    assert!(png_link_diff.image_diff.is_none());
}

#[test]
fn p1_16_full_commit_message_and_nul_framing_consistent_across_history_detail_and_amend() {
    use crate::repo_manager::RepoManager;

    let repo = init_main_branch_fixture_repo("turret-reader-p116-full-message");
    let root = repo.path();
    let msg_tmp = ExclusiveTempDir::new_or_panic("turret-reader-p116-msgs");

    // 父提交：多行首段 + 0x1f 控制分隔符
    let parent_msg_path = msg_tmp.path().join("parent.msg");
    fs::write(
        &parent_msg_path,
        "父标题\n父首段第二行\n\n父正文含\x1f分隔符\n",
    )
    .expect("write parent msg");
    write_file_rel(root, "a.txt", b"v1\n");
    assert_git_ok(root, &["add", "a.txt"]);
    assert_git_ok(
        root,
        &[
            "commit",
            "--cleanup=verbatim",
            "-F",
            parent_msg_path.to_str().expect("parent msg path"),
        ],
    );

    // 子提交：CRLF + 多行首段 `标题\r\n第二行\r\n\r\n正文` + 标题与正文均含 0x1f
    let child_msg_path = msg_tmp.path().join("child.msg");
    fs::write(
        &child_msg_path,
        "标题\x1f首行\r\n第二行\r\n\r\n正文\x1f保留\r\n",
    )
    .expect("write child msg");
    write_file_rel(root, "a.txt", b"v2\n");
    assert_git_ok(root, &["add", "a.txt"]);
    assert_git_ok(
        root,
        &[
            "commit",
            "--cleanup=verbatim",
            "-F",
            child_msg_path.to_str().expect("child msg path"),
        ],
    );
    let head_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, _) = block_on(manager.open_repo_handle(root, None)).expect("open p116 repo");

    let history = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: None,
            cursor: None,
            limit: 10,
            request_id: "p116-hist".to_string(),
        },
        &env_state,
    ))
    .expect("p116 history");
    assert_eq!(history.entries.len(), 2);
    assert_eq!(history.entries[0].subject, "标题\x1f首行");
    assert_eq!(history.entries[1].subject, "父标题");

    let detail = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: head_oid.clone(),
            parent_oid: None,
            request_id: "p116-detail".to_string(),
        },
        &env_state,
    ))
    .expect("p116 detail");
    assert_eq!(detail.subject, "标题\x1f首行");
    assert_eq!(detail.body, "第二行\n\n正文\x1f保留");
    assert_eq!(detail.parents.len(), 1);
    assert_eq!(detail.parents[0].subject, "父标题");

    let amend = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("p116 amend baseline");
    assert_eq!(amend.subject, "标题\x1f首行");
    assert_eq!(amend.body, "第二行\n\n正文\x1f保留");
    // 三处完全一致
    assert_eq!(history.entries[0].subject, detail.subject);
    assert_eq!(detail.subject, amend.subject);
    assert_eq!(detail.body, amend.body);
}

#[test]
fn p1_17_amend_eligibility_blocks_cherry_pick_resolved_and_all_in_progress_states() {
    use crate::repo_manager::RepoManager;

    let repo = init_main_branch_fixture_repo("turret-reader-p117-amend-states");
    let root = repo.path();
    let git_dir = root.join(".git");

    // 基础提交 + 分支冲突样本
    write_file_rel(root, "shared.txt", b"base\n");
    assert_git_ok(root, &["add", "shared.txt"]);
    assert_git_ok(root, &["commit", "-m", "base"]);
    let base_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    assert_git_ok(root, &["checkout", "-b", "topic"]);
    write_file_rel(root, "shared.txt", b"topic conflict\n");
    assert_git_ok(root, &["add", "shared.txt"]);
    assert_git_ok(root, &["commit", "-m", "topic change"]);
    let topic_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    assert_git_ok(root, &["checkout", "main"]);
    write_file_rel(root, "shared.txt", b"main v2\n");
    assert_git_ok(root, &["add", "shared.txt"]);
    assert_git_ok(root, &["commit", "-m", "main v2"]);
    let main_v2_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, _) = block_on(manager.open_repo_handle(root, None)).expect("open p117 repo");

    // 1. 核心场景：cherry-pick 冲突已全部解决并暂存（冲突数为 0），但 CHERRY_PICK_HEAD 仍存在 -> 必须禁止 Amend
    let cp_out = run_git_fixture(root, &["cherry-pick", &topic_oid]);
    assert!(!cp_out.status.success(), "cherry-pick must conflict");
    write_file_rel(root, "shared.txt", b"resolved cherry-pick\n");
    assert_git_ok(root, &["add", "shared.txt"]);
    assert!(
        assert_git_ok(root, &["ls-files", "-u"]).trim().is_empty(),
        "conflicts must be fully resolved and staged (conflict_count == 0)"
    );
    assert!(git_dir.join("CHERRY_PICK_HEAD").is_file());

    assert_eq!(
        check_amend_allowed(
            &git_dir,
            HeadKind::Normal,
            Some(&main_v2_oid),
            RepoOperationKind::CherryPicking,
            false,
        ),
        Err(AmendBlockReason::CherryPickInProgress)
    );
    let cp_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline during resolved cherry-pick");
    assert!(
        !cp_base.can_amend_message_only,
        "cherry-pick with resolved conflicts while CHERRY_PICK_HEAD exists must disallow amend"
    );
    assert_git_ok(root, &["cherry-pick", "--abort"]);

    // 2. REVERT_HEAD（冲突已解决并暂存，冲突数为 0）-> 必须禁止 Amend
    write_file_rel(root, "shared.txt", b"main v3\n");
    assert_git_ok(root, &["add", "shared.txt"]);
    assert_git_ok(root, &["commit", "-m", "main v3"]);
    let rv_out = run_git_fixture(root, &["revert", "--no-edit", &main_v2_oid]);
    assert!(!rv_out.status.success(), "revert must conflict");
    write_file_rel(root, "shared.txt", b"resolved revert\n");
    assert_git_ok(root, &["add", "shared.txt"]);
    assert!(assert_git_ok(root, &["ls-files", "-u"]).trim().is_empty());
    assert!(git_dir.join("REVERT_HEAD").is_file());

    let rv_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline during resolved revert");
    assert!(!rv_base.can_amend_message_only);
    assert_git_ok(root, &["revert", "--abort"]);

    // 3. BISECT_LOG（真实 git bisect 进行中）-> 必须禁止 Amend
    assert_git_ok(root, &["bisect", "start", "HEAD", &base_oid]);
    assert!(git_dir.join("BISECT_LOG").is_file());
    let bisect_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline during bisect");
    assert!(!bisect_base.can_amend_message_only);
    assert_git_ok(root, &["bisect", "reset"]);

    // 4. rebase-merge 与 rebase-apply（含 applying / rebasing）及 MERGE_HEAD -> 均禁止 Amend
    let head_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();
    let rebase_merge_dir = git_dir.join("rebase-merge");
    fs::create_dir_all(&rebase_merge_dir).expect("create rebase-merge");
    let rm_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline during rebase-merge");
    assert!(!rm_base.can_amend_message_only);
    fs::remove_dir_all(&rebase_merge_dir).expect("cleanup rebase-merge");

    let rebase_apply_dir = git_dir.join("rebase-apply");
    fs::create_dir_all(&rebase_apply_dir).expect("create rebase-apply");
    fs::write(rebase_apply_dir.join("applying"), b"\n").expect("write applying marker");
    let ra_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline during rebase-apply/applying");
    assert!(!ra_base.can_amend_message_only);
    assert_eq!(
        check_amend_allowed(
            &git_dir,
            HeadKind::Normal,
            Some(&head_oid),
            RepoOperationKind::None,
            false,
        ),
        Err(AmendBlockReason::RebaseInProgress)
    );
    fs::remove_dir_all(&rebase_apply_dir).expect("cleanup rebase-apply");

    // 清理全部进行中标记后恢复允许 Amend
    let clean_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("clean amend baseline");
    assert!(clean_base.can_amend_message_only);
}

#[test]
fn p2_05_amend_baseline_distinguishes_local_tracking_branch_from_real_remote_upstream() {
    use crate::repo_manager::RepoManager;

    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p205-local-tracking");
    let work_dir = sandbox.path().join("work");
    let bare_dir = sandbox.path().join("origin.git");
    fs::create_dir_all(&work_dir).expect("create work dir");
    fs::create_dir_all(&bare_dir).expect("create bare dir");

    assert_git_ok(&work_dir, &["init"]);
    assert_git_ok(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    assert_git_ok(
        &work_dir,
        &["config", "--local", "user.name", "Turret Test"],
    );
    assert_git_ok(
        &work_dir,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&work_dir, &["config", "--local", "core.autocrlf", "false"]);

    write_file_rel(&work_dir, "a.txt", b"v1\n");
    assert_git_ok(&work_dir, &["add", "a.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "main commit"]);

    // 创建本地跟踪分支 `feat/local-track` 跟踪本地 `main`（branch.feat/local-track.remote = .）
    assert_git_ok(&work_dir, &["checkout", "-b", "feat/local-track", "main"]);
    assert_git_ok(&work_dir, &["branch", "--set-upstream-to=main"]);
    assert_eq!(
        assert_git_ok(
            &work_dir,
            &["config", "--get", "branch.feat/local-track.remote"]
        )
        .trim(),
        "."
    );

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, _) = block_on(manager.open_repo_handle(&work_dir, None)).expect("open p205 repo");

    // 本地跟踪分支绝不可误判为已推送远端
    let local_track_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline on local tracking branch");
    assert!(
        !local_track_base.is_pushed_to_upstream,
        "local tracking branch (remote=.) must NOT be reported as pushed to remote upstream"
    );
    assert_eq!(local_track_base.upstream_ref, None);

    // 绑定真实 bare 远端并 push -u 后，才应报告 is_pushed_to_upstream = true
    assert_git_ok(&bare_dir, &["init", "--bare"]);
    let bare_str = bare_dir.to_string_lossy().into_owned();
    assert_git_ok(&work_dir, &["remote", "add", "origin", &bare_str]);
    assert_git_ok(&work_dir, &["push", "-u", "origin", "feat/local-track"]);

    let remote_track_base = block_on(get_amend_baseline_with_env(
        &handle,
        AmendBaselineRequest {
            repo_id: handle.repo_id().to_string(),
        },
        &env_state,
    ))
    .expect("amend baseline after real remote push");
    assert!(remote_track_base.is_pushed_to_upstream);
    assert_eq!(
        remote_track_base.upstream_ref.as_deref(),
        Some("refs/remotes/origin/feat/local-track")
    );
}

#[test]
fn p2_06_history_and_detail_badges_preserve_valid_slash_head_refs_and_filter_remote_symref() {
    use crate::repo_manager::RepoManager;

    let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p206-badges");
    let bare_dir = sandbox.path().join("origin.git");
    let work_dir = sandbox.path().join("work");
    fs::create_dir_all(&bare_dir).expect("create bare dir");
    fs::create_dir_all(&work_dir).expect("create work dir");

    assert_git_ok(&bare_dir, &["init", "--bare"]);
    assert_git_ok(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let bare_str = bare_dir.to_string_lossy().into_owned();

    assert_git_ok(&work_dir, &["init"]);
    assert_git_ok(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    assert_git_ok(
        &work_dir,
        &["config", "--local", "user.name", "Turret Test"],
    );
    assert_git_ok(
        &work_dir,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    assert_git_ok(&work_dir, &["config", "--local", "core.autocrlf", "false"]);
    assert_git_ok(&work_dir, &["remote", "add", "origin", &bare_str]);

    write_file_rel(&work_dir, "readme.txt", b"hello\n");
    assert_git_ok(&work_dir, &["add", "readme.txt"]);
    assert_git_ok(&work_dir, &["commit", "-m", "initial commit"]);
    assert_git_ok(&work_dir, &["push", "-u", "origin", "main"]);
    assert_git_ok(&work_dir, &["remote", "set-head", "origin", "main"]);

    // 创建合法的 `refs/heads/staging/HEAD` 本地分支与 `refs/tags/releases/HEAD` 标签
    assert_git_ok(&work_dir, &["branch", "staging/HEAD"]);
    assert_git_ok(&work_dir, &["tag", "releases/HEAD"]);
    let head_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
        .trim()
        .to_ascii_lowercase();

    let env_state = EnvFixState::new();
    let manager = RepoManager::new(env_state.clone());
    let (handle, _) = block_on(manager.open_repo_handle(&work_dir, None)).expect("open p206 repo");

    let history = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: None,
            cursor: None,
            limit: 10,
            request_id: "p206-hist".to_string(),
        },
        &env_state,
    ))
    .expect("p206 history");
    let hist_badges = &history.entries[0].ref_badges;
    assert!(
        hist_badges.iter().any(|b| b == "staging/HEAD"),
        "valid local branch refs/heads/staging/HEAD must be preserved, got: {hist_badges:?}"
    );
    assert!(
        hist_badges.iter().any(|b| b == "tag: releases/HEAD"),
        "valid tag refs/tags/releases/HEAD must be preserved, got: {hist_badges:?}"
    );
    assert!(
        hist_badges.iter().any(|b| b == "origin/main"),
        "remote tracking branch origin/main must be preserved, got: {hist_badges:?}"
    );
    assert!(
        !hist_badges
            .iter()
            .any(|b| b == "origin/HEAD" || b.starts_with("origin/HEAD -> ")),
        "real remote symref origin/HEAD must be filtered out, got: {hist_badges:?}"
    );

    let detail = block_on(get_commit_detail_with_env(
        &handle,
        CommitDetailRequest {
            repo_id: handle.repo_id().to_string(),
            commit_oid: head_oid.clone(),
            parent_oid: None,
            request_id: "p206-detail".to_string(),
        },
        &env_state,
    ))
    .expect("p206 detail");
    assert!(detail.ref_badges.iter().any(|b| b == "staging/HEAD"));
    assert!(detail.ref_badges.iter().any(|b| b == "tag: releases/HEAD"));
    assert!(!detail
        .ref_badges
        .iter()
        .any(|b| b == "origin/HEAD" || b.starts_with("origin/HEAD -> ")));

    // 检出到 `staging/HEAD` 时，`HEAD -> staging/HEAD` 也必须完整保留
    assert_git_ok(&work_dir, &["checkout", "staging/HEAD"]);
    let checked_out_hist = block_on(list_history_with_env(
        &handle,
        CommitHistoryRequest {
            repo_id: handle.repo_id().to_string(),
            ref_name: None,
            cursor: None,
            limit: 10,
            request_id: "p206-hist-co".to_string(),
        },
        &env_state,
    ))
    .expect("p206 checked out staging/HEAD history");
    assert!(
        checked_out_hist.entries[0]
            .ref_badges
            .iter()
            .any(|b| b == "HEAD -> staging/HEAD"),
        "HEAD -> staging/HEAD must be preserved, got: {:?}",
        checked_out_hist.entries[0].ref_badges
    );
}
