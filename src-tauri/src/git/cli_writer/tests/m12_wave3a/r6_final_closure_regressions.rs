//! M1.2 Wave 3A 第 6 轮最终收口精准回归测试（清零第 5 轮复审检出的 3 项 P0 + 2 项 P1 = 5 项缺陷）：
//! - W3A-R5-P0-01：Stash Apply / Pop 遇文件与目录冲突时，双方向精确保护 `d~Stashed changes`、
//!   `d~Updated upstream` 及递增后缀（如 `d~Stashed changes_0`）上的 ignored 文件，并覆盖 `before_spawn` 冻结拦截；
//! - W3A-R5-P0-02：多提交 Revert Continue 与首次 Revert 统一保护 `node~HEAD`、递增后缀 `node~HEAD_0`
//!   及第二侧 `node~parent of <short> (<subject>)`（含 `/` 清洗与多行首段主题），拒绝后 HEAD/Index/todo/ignored 全零变动；
//! - W3A-R5-P0-03：`restoreIndex=true` 执行 Stash Apply / Pop 且写前 Index 存在未提交改动时写前拒绝，
//!   完整保留原 Index 中的 B、工作区 C 与目标 Stash OID，且不影响 `restoreIndex=false` 或无暂存变更 Stash；
//! - W3A-R5-P1-01：真实 Git 2.44（严格拒绝 `merge-tree` 传入裸树 OID）与本机 Git 2.45+ 版本矩阵回归，
//!   覆盖普通 Stash Apply / Pop、多提交（含 3 提交链式）Revert Continue 与根提交 Revert；
//! - W3A-R5-P1-02：`*.txt -text filter=dos`（CRLF→LF clean filter）干净工作区可正常执行 Hard Reset，
//!   且真实内容修改、`before_spawn` 原始字节篡改与无有效 clean filter 的 `-text` CRLF 修改仍严格拒绝。

use super::*;
use crate::ipc::{
    ResetCommitRequest, ResetMode, RevertCommitRequest, RevertContinueRequest, StashApplyRequest,
    StashListRequest, StashPopRequest, StashSaveRequest,
};

/// 编译零依赖跨平台 Git 2.44 `merge-tree` 严格提交解析模拟包装器（零平台 `#[cfg]`）：
/// 复现 Git 2.44 `builtin/merge-tree.c:407-432` 要求 `--merge-base` 与两侧参数均必须解析为提交对象，
/// 任何裸树对象（如 `git write-tree` 或 `EMPTY_TREE_OID`）直接退出 128 并输出 `fatal: ... - not something we can merge`。
fn build_cross_platform_git_244_merge_tree_sim_binary_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-r6-git244-sim-build");
        let src_path = build_dir.path().join("git244_sim.rs");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let out_path = build_dir
            .path()
            .join(if is_windows { "git.exe" } else { "git" });
        let source = r#"use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::process::{Command, Stdio};

fn resolve_object_type(real_git: &str, rev: &str) -> Option<String> {
    let out = Command::new(real_git)
        .args(["--no-optional-locks", "cat-file", "-t", rev])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn is_peelable_commit(real_git: &str, rev: &str) -> bool {
    let spec = format!("{rev}^{{commit}}");
    Command::new(real_git)
        .args(["--no-optional-locks", "rev-parse", "--verify", "--quiet", &spec])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn main() {
    let exe = env::current_exe().expect("resolve sim exe");
    let cfg_path = exe.parent().expect("sim dir").join("git244_sim.cfg");
    let cfg_raw = fs::read_to_string(&cfg_path).expect("read git244_sim.cfg");
    let mut lines = cfg_raw.lines();
    let real_git = lines.next().expect("real_git").trim().to_string();
    let log_path = lines.next().expect("log_path").trim().to_string();

    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(mt_pos) = args.iter().position(|a| a == "merge-tree") {
        let mt_args = &args[mt_pos + 1..];
        let mut merge_base: Option<String> = None;
        let mut positionals: Vec<String> = Vec::new();
        let mut i = 0usize;
        while i < mt_args.len() {
            let tok = &mt_args[i];
            if let Some(val) = tok.strip_prefix("--merge-base=") {
                merge_base = Some(val.to_string());
                i += 1;
                continue;
            }
            if tok == "--merge-base" && i + 1 < mt_args.len() {
                merge_base = Some(mt_args[i + 1].clone());
                i += 2;
                continue;
            }
            if tok == "--" {
                positionals.extend(mt_args[i + 1..].iter().cloned());
                break;
            }
            if tok.starts_with('-') {
                i += 1;
                continue;
            }
            positionals.push(tok.clone());
            i += 1;
        }

        let mut check_items: Vec<(&str, String)> = Vec::new();
        if let Some(base) = merge_base {
            check_items.push(("base", base));
        }
        if let Some(s1) = positionals.first() {
            check_items.push(("side1", s1.clone()));
        }
        if let Some(s2) = positionals.get(1) {
            check_items.push(("side2", s2.clone()));
        }

        let mut log_parts: Vec<String> = Vec::new();
        for (role, rev) in &check_items {
            let obj_ty = resolve_object_type(&real_git, rev).unwrap_or_else(|| "unknown".to_string());
            log_parts.push(format!("{role}={obj_ty}"));
            if !is_peelable_commit(&real_git, rev) {
                let mut f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
                    .expect("open log");
                let _ = writeln!(f, "REJECTED {}", log_parts.join(" "));
                let _ = writeln!(
                    std::io::stderr(),
                    "fatal: {rev} - not something we can merge"
                );
                std::process::exit(128);
            }
        }
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .expect("open log");
        let _ = writeln!(f, "OK {}", log_parts.join(" "));
    }

    let status = Command::new(&real_git)
        .args(env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .expect("spawn real git");
    std::process::exit(status.code().unwrap_or(1));
}
"#;
        fs::write(&src_path, source).expect("write git244_sim.rs");
        let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
            if is_windows {
                OsString::from("rustc.exe")
            } else {
                OsString::from("rustc")
            }
        });
        let status = std::process::Command::new(rustc_bin)
            .args([
                OsString::from("--edition=2021"),
                src_path.as_os_str().to_os_string(),
                OsString::from("-o"),
                out_path.as_os_str().to_os_string(),
            ])
            .status()
            .expect("compile git244 sim helper");
        assert!(status.success(), "compiling git244 sim helper failed");
        fs::read(&out_path).expect("read compiled git244 sim helper")
    })
}

/// 编译零依赖跨平台 DOS 换行 clean/smudge 过滤器辅助程序（`--clean`：CRLF→LF；`--smudge`：LF→CRLF）
fn build_cross_platform_dos_filter_binary_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-r6-dos-filter-build");
        let src_path = build_dir.path().join("dos_filter.rs");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let out_path = build_dir
            .path()
            .join(if is_windows { "dos-filter.exe" } else { "dos-filter" });
        let source = r#"use std::env;
use std::io::{self, Read, Write};

fn main() {
    let mode = env::args().nth(1).unwrap_or_else(|| "--clean".to_string());
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input).expect("read stdin");
    let mut out = Vec::with_capacity(input.len() + 16);
    if mode == "--smudge" {
        let mut i = 0usize;
        while i < input.len() {
            if input[i] == b'\r' && i + 1 < input.len() && input[i + 1] == b'\n' {
                out.push(b'\r');
                out.push(b'\n');
                i += 2;
            } else if input[i] == b'\n' {
                out.push(b'\r');
                out.push(b'\n');
                i += 1;
            } else {
                out.push(input[i]);
                i += 1;
            }
        }
    } else {
        let mut i = 0usize;
        while i < input.len() {
            if input[i] == b'\r' && i + 1 < input.len() && input[i + 1] == b'\n' {
                out.push(b'\n');
                i += 2;
            } else {
                out.push(input[i]);
                i += 1;
            }
        }
    }
    io::stdout().write_all(&out).expect("write stdout");
}
"#;
        fs::write(&src_path, source).expect("write dos_filter.rs");
        let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
            if is_windows {
                OsString::from("rustc.exe")
            } else {
                OsString::from("rustc")
            }
        });
        let status = std::process::Command::new(rustc_bin)
            .args([
                OsString::from("--edition=2021"),
                src_path.as_os_str().to_os_string(),
                OsString::from("-o"),
                out_path.as_os_str().to_os_string(),
            ])
            .status()
            .expect("compile dos filter helper");
        assert!(status.success(), "compiling dos filter helper failed");
        fs::read(&out_path).expect("read compiled dos filter helper")
    })
}

/// W3A-R5-P0-01：Stash Apply / Pop 在文件与目录冲突双方向上均必须保护真实冲突派生落点上的 ignored 文件：
/// - 方向 1（Stash 为普通文件 `d` vs 当前分支目录 `d/x`）：保护 `d~Stashed changes` 及占位递增后缀 `d~Stashed changes_0`；
/// - 方向 2（Stash 为目录 `d/x` vs 当前分支普通文件 `d`）：保护 `d~Updated upstream`；
/// - 同步验证 Apply、Pop 与 `before_spawn` 晚到写入拦截，且移除 ignored 后可正常产生预期冲突落点。
#[test]
fn r6_p0_01_stash_apply_and_pop_protect_df_conflict_derived_ignored_files_both_directions() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r6-p001-d0");

        // === 方向 1：Stash 含普通文件 `d`，当前分支含目录 `d/x` -> 真实落点 `d~Stashed changes` / `d~Stashed changes_0` ===
        {
            let repo = TempGitRepo::new("turret-m12-r6-p001-dir1", true);
            repo.write_file(".gitignore", b"d~*\n");
            repo.write_file("base.txt", b"base\n");
            repo.git_ok(&["add", ".gitignore", "base.txt"]);
            repo.git_ok(&["commit", "-m", "chore: base ignore d~*"]);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, _) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open dir1 repo");

            // Stash 保存新增并暂存的普通文件 `d`
            repo.write_file("d", b"stash regular file d\n");
            repo.git_ok(&["add", "d"]);
            let snap_save = handle.refresh_snapshot(None).await.expect("refresh save");
            let saved = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap_save.repo_id.clone(),
                    message: Some("R6-P0-01 stash file d".to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: "op-r6-p001-save-dir1".to_string(),
                    expected_state_version: snap_save.state_version,
                    expected_index_version: snap_save.index_version,
                },
            )
            .await
            .expect("save stash file d");
            let stash_oid = saved.created_stash_oid.expect("stash oid");

            // 当前分支提交目录 `d/x`
            repo.write_file("d/x", b"branch dir d/x\n");
            repo.git_ok(&["add", "d/x"]);
            repo.git_ok(&["commit", "-m", "feat: commit dir d/x"]);

            // 1a. 工作区存在被忽略的本地文件 `d~Stashed changes` -> Apply 与 Pop 均必须写前拒绝
            let secret_stashed = b"LOCAL_IGNORED_STASHED_CHANGES_SECRET\n";
            repo.write_file("d~Stashed changes", secret_stashed);

            let snap_apply = handle.refresh_snapshot(None).await.expect("refresh apply");
            let apply_err = crate::commands::repo_stash_apply_in_state(
                &app_state,
                StashApplyRequest {
                    repo_id: snap_apply.repo_id.clone(),
                    expected_stash_oid: stash_oid.clone(),
                    restore_index: false,
                    operation_id: "op-r6-p001-apply-dir1".to_string(),
                    expected_state_version: snap_apply.state_version,
                    expected_index_version: snap_apply.index_version,
                },
            )
            .await
            .expect_err("Apply MUST block overwriting ignored d~Stashed changes");
            assert_eq!(apply_err.code, AppErrorCode::RepoConflict);
            let apply_d = apply_err.details.as_ref().expect("apply details");
            assert_eq!(
                apply_d["reason"],
                "stash_apply_would_overwrite_untracked_or_ignored"
            );
            assert!(
                apply_d["conflictingPaths"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v == "d~Stashed changes")),
                "conflictingPaths MUST report d~Stashed changes: {apply_d:?}"
            );
            assert_eq!(repo.read_file("d~Stashed changes"), secret_stashed);

            let snap_pop = handle.latest_snapshot();
            let pop_err = crate::commands::repo_stash_pop_in_state(
                &app_state,
                StashPopRequest {
                    repo_id: snap_pop.repo_id.clone(),
                    expected_stash_oid: stash_oid.clone(),
                    restore_index: false,
                    operation_id: "op-r6-p001-pop-dir1".to_string(),
                    expected_state_version: snap_pop.state_version,
                    expected_index_version: snap_pop.index_version,
                },
            )
            .await
            .expect_err("Pop MUST block overwriting ignored d~Stashed changes");
            assert_eq!(pop_err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                pop_err.details.as_ref().expect("pop details")["reason"],
                "stash_apply_would_overwrite_untracked_or_ignored"
            );
            assert_eq!(repo.read_file("d~Stashed changes"), secret_stashed);

            // 1b. 递增后缀回归：将 `d~Stashed changes` 变为已跟踪文件，并在 `d~Stashed changes_0` 放置 ignored 文件
            repo.write_file("d~Stashed changes", b"tracked collision holder\n");
            repo.git_ok(&["add", "-f", "d~Stashed changes"]);
            repo.git_ok(&["commit", "-m", "feat: track d~Stashed changes"]);
            let secret_suffix_0 = b"LOCAL_IGNORED_STASHED_CHANGES_0_SECRET\n";
            repo.write_file("d~Stashed changes_0", secret_suffix_0);

            let snap_sfx = handle.refresh_snapshot(None).await.expect("refresh suffix 0");
            let sfx_apply_err = crate::commands::repo_stash_apply_in_state(
                &app_state,
                StashApplyRequest {
                    repo_id: snap_sfx.repo_id.clone(),
                    expected_stash_oid: stash_oid.clone(),
                    restore_index: false,
                    operation_id: "op-r6-p001-apply-suffix0".to_string(),
                    expected_state_version: snap_sfx.state_version,
                    expected_index_version: snap_sfx.index_version,
                },
            )
            .await
            .expect_err("Apply MUST block overwriting ignored d~Stashed changes_0");
            assert_eq!(sfx_apply_err.code, AppErrorCode::RepoConflict);
            assert!(
                sfx_apply_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("conflictingPaths"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|arr| arr.iter().any(|v| v == "d~Stashed changes_0")),
                "conflictingPaths MUST report d~Stashed changes_0: {:?}",
                sfx_apply_err.details
            );
            assert_eq!(repo.read_file("d~Stashed changes_0"), secret_suffix_0);

            let sfx_pop_err = crate::commands::repo_stash_pop_in_state(
                &app_state,
                StashPopRequest {
                    repo_id: snap_sfx.repo_id.clone(),
                    expected_stash_oid: stash_oid.clone(),
                    restore_index: false,
                    operation_id: "op-r6-p001-pop-suffix0".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                    expected_index_version: handle.latest_snapshot().index_version,
                },
            )
            .await
            .expect_err("Pop MUST block overwriting ignored d~Stashed changes_0");
            assert_eq!(sfx_pop_err.code, AppErrorCode::RepoConflict);
            assert_eq!(repo.read_file("d~Stashed changes_0"), secret_suffix_0);

            // 1c. `before_spawn` 晚到创建 `d~Stashed changes_0` -> 冻结集合必须拦截
            fs::remove_file(repo.path().join("d~Stashed changes_0")).expect("rm suffix0");
            let snap_late = handle.refresh_snapshot(None).await.expect("refresh late");
            let token = handle.session_token();
            let rp = repo.path().to_path_buf();
            let late_err = stash_apply_with_hooks(
                &handle,
                &token,
                StashApplyRequest {
                    repo_id: snap_late.repo_id.clone(),
                    expected_stash_oid: stash_oid.clone(),
                    restore_index: false,
                    operation_id: "op-r6-p001-apply-late-suffix0".to_string(),
                    expected_state_version: snap_late.state_version,
                    expected_index_version: snap_late.index_version,
                },
                None,
                StashApplyPopTestHooks {
                    before_spawn: Some(Box::new(move || {
                        fs::write(rp.join("d~Stashed changes_0"), b"LATE_IGNORED_SUFFIX_0\n")
                            .expect("write late suffix 0");
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("before_spawn late ignored d~Stashed changes_0 MUST be blocked");
            assert_eq!(late_err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                late_err.details.as_ref().expect("late details")["reason"],
                "protected_worktree_path_drifted_before_spawn"
            );
            assert_eq!(
                repo.read_file("d~Stashed changes_0"),
                b"LATE_IGNORED_SUFFIX_0\n"
            );

            // 确认 Stash 依然完整保留
            let list = crate::commands::repo_list_stashes_in_state(
                &app_state,
                StashListRequest {
                    repo_id: snap_apply.repo_id.clone(),
                },
            )
            .await
            .expect("list dir1 stashes");
            assert_eq!(list.stashes.len(), 1);
            assert_eq!(list.stashes[0].stash_oid, stash_oid);
        }

        // === 方向 2：Stash 含目录 `d/x`，当前分支含普通文件 `d` -> 真实落点 `d~Updated upstream` ===
        {
            let repo = TempGitRepo::new("turret-m12-r6-p001-dir2", true);
            repo.write_file(".gitignore", b"d~*\n");
            repo.write_file("base.txt", b"base\n");
            repo.git_ok(&["add", ".gitignore", "base.txt"]);
            repo.git_ok(&["commit", "-m", "chore: base ignore d~*"]);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, _) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open dir2 repo");

            // Stash 保存新增目录 `d/x`
            repo.write_file("d/x", b"stash dir d/x\n");
            repo.git_ok(&["add", "d/x"]);
            let snap_save = handle.refresh_snapshot(None).await.expect("refresh save");
            let saved = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap_save.repo_id.clone(),
                    message: Some("R6-P0-01 stash dir d/x".to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: "op-r6-p001-save-dir2".to_string(),
                    expected_state_version: snap_save.state_version,
                    expected_index_version: snap_save.index_version,
                },
            )
            .await
            .expect("save stash dir d/x");
            let stash_oid = saved.created_stash_oid.expect("stash oid");

            // 当前分支提交普通文件 `d`
            repo.write_file("d", b"branch regular file d\n");
            repo.git_ok(&["add", "d"]);
            repo.git_ok(&["commit", "-m", "feat: commit file d"]);

            // 工作区存在被忽略的本地文件 `d~Updated upstream` -> Apply 与 Pop 均必须写前拒绝
            let secret_upstream = b"LOCAL_IGNORED_UPDATED_UPSTREAM_SECRET\n";
            repo.write_file("d~Updated upstream", secret_upstream);

            let snap_apply = handle.refresh_snapshot(None).await.expect("refresh apply");
            let apply_err = crate::commands::repo_stash_apply_in_state(
                &app_state,
                StashApplyRequest {
                    repo_id: snap_apply.repo_id.clone(),
                    expected_stash_oid: stash_oid.clone(),
                    restore_index: false,
                    operation_id: "op-r6-p001-apply-dir2".to_string(),
                    expected_state_version: snap_apply.state_version,
                    expected_index_version: snap_apply.index_version,
                },
            )
            .await
            .expect_err("Apply MUST block overwriting ignored d~Updated upstream");
            assert_eq!(apply_err.code, AppErrorCode::RepoConflict);
            let apply_d = apply_err.details.as_ref().expect("apply details");
            assert_eq!(
                apply_d["reason"],
                "stash_apply_would_overwrite_untracked_or_ignored"
            );
            assert!(
                apply_d["conflictingPaths"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v == "d~Updated upstream")),
                "conflictingPaths MUST report d~Updated upstream: {apply_d:?}"
            );
            assert_eq!(repo.read_file("d~Updated upstream"), secret_upstream);

            let snap_pop = handle.latest_snapshot();
            let pop_err = crate::commands::repo_stash_pop_in_state(
                &app_state,
                StashPopRequest {
                    repo_id: snap_pop.repo_id.clone(),
                    expected_stash_oid: stash_oid.clone(),
                    restore_index: false,
                    operation_id: "op-r6-p001-pop-dir2".to_string(),
                    expected_state_version: snap_pop.state_version,
                    expected_index_version: snap_pop.index_version,
                },
            )
            .await
            .expect_err("Pop MUST block overwriting ignored d~Updated upstream");
            assert_eq!(pop_err.code, AppErrorCode::RepoConflict);
            assert_eq!(repo.read_file("d~Updated upstream"), secret_upstream);

            // 移除 ignored 文件后，正常 Apply 应执行并由真实 Git 写入 `d~Updated upstream`（无假阳性）
            fs::remove_file(repo.path().join("d~Updated upstream")).expect("rm ignored upstream");
            let snap_ok = handle.refresh_snapshot(None).await.expect("refresh ok");
            let ok_resp = crate::commands::repo_stash_apply_in_state(
                &app_state,
                StashApplyRequest {
                    repo_id: snap_ok.repo_id.clone(),
                    expected_stash_oid: stash_oid,
                    restore_index: false,
                    operation_id: "op-r6-p001-apply-dir2-ok".to_string(),
                    expected_state_version: snap_ok.state_version,
                    expected_index_version: snap_ok.index_version,
                },
            )
            .await
            .expect("Apply without ignored file at d~Updated upstream MUST proceed with D/F conflict");
            assert!(ok_resp.has_conflicts);
            assert_eq!(
                repo.read_file("d~Updated upstream"),
                b"branch regular file d\n"
            );
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R5-P0-02：多提交 Revert Continue 与首次 Revert 统一保护真实冲突派生路径：
/// - Continue 后续提交冲突保护 `node~HEAD` 及递增后缀 `node~HEAD_0`；
/// - Continue 与首次 Revert 共同保护第二侧 `node~parent of <short> (<subject>)`（含 `/` 清洗与多行首段主题）；
/// - 拒绝后严格断言 HEAD、Index、sequencer/todo 与 ignored 文件字节零变动。
#[test]
fn r6_p0_02_revert_and_revert_continue_protect_conflict_derived_ignored_paths_both_sides() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r6-p002-d0");

        // === 子场景 A：多提交 Revert Continue，C2 恢复目录 `node/inner` 与当前文件 `node` 冲突 -> 保护 `node~HEAD` 与 `node~HEAD_0` ===
        {
            let repo = TempGitRepo::new("turret-m12-r6-p002-cont-head", true);
            repo.write_file(".gitignore", b"node~*\n");
            repo.write_file("a.txt", b"a0\n");
            repo.write_file("node/inner", b"inner0\n");
            repo.git_ok(&["add", ".gitignore", "a.txt", "node/inner"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("a.txt", b"a1\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1 modify a.txt"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["rm", "node/inner"]);
            repo.git_ok(&["commit", "-m", "feat: c2 remove node/inner"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a3\n");
            repo.write_file("node", b"regular file node in c3\n");
            repo.git_ok(&["add", "a.txt", "node"]);
            repo.git_ok(&["commit", "-m", "feat: c3 add file node and modify a.txt"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let multi_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("run multi-commit revert");
            assert!(!multi_out.status.success(), "must pause on C1 conflict");

            repo.write_file("a.txt", b"a-resolved\n");
            repo.git_ok(&["add", "a.txt"]);

            let secret_head = b"PRECIOUS_IGNORED_NODE_TILDE_HEAD\n";
            repo.write_file("node~HEAD", secret_head);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo A");
            assert_eq!(snap.operation_kind, RepoOperationKind::Reverting);
            assert_eq!(snap.conflict_count, 0);

            let idx_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
            let todo_before =
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo");

            let err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r6-p002-cont-block-node-head".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST block overwriting ignored node~HEAD");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            let details = err.details.as_ref().expect("details");
            assert_eq!(
                details["reason"],
                "revert_continue_would_overwrite_untracked_or_ignored"
            );
            assert!(
                details["conflictingPaths"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v == "node~HEAD")),
                "conflictingPaths MUST contain node~HEAD: {details:?}"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx after"),
                idx_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo"),
                todo_before
            );
            assert_eq!(repo.read_file("node~HEAD"), secret_head);

            // 递增后缀验证：将 `node~HEAD` 暂存为已跟踪占位，在 `node~HEAD_0` 放 ignored 文件 -> 必须保护 `node~HEAD_0`
            repo.write_file("node~HEAD", b"staged collision holder\n");
            repo.git_ok(&["add", "-f", "node~HEAD"]);
            let secret_head_0 = b"PRECIOUS_IGNORED_NODE_TILDE_HEAD_0\n";
            repo.write_file("node~HEAD_0", secret_head_0);
            let idx_before_0 = fs::read(repo.path().join(".git").join("index")).expect("idx0");
            let snap_0 = handle.refresh_snapshot(None).await.expect("refresh 0");

            let err_0 = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap_0.repo_id.clone(),
                    operation_id: "op-r6-p002-cont-block-node-head-0".to_string(),
                    expected_state_version: snap_0.state_version,
                    expected_index_version: Some(snap_0.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST block overwriting ignored node~HEAD_0");
            assert_eq!(err_0.code, AppErrorCode::RepoConflict);
            assert!(
                err_0
                    .details
                    .as_ref()
                    .and_then(|d| d.get("conflictingPaths"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|arr| arr.iter().any(|v| v == "node~HEAD_0")),
                "conflictingPaths MUST contain node~HEAD_0: {:?}",
                err_0.details
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx0 after"),
                idx_before_0
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo0"),
                todo_before
            );
            assert_eq!(repo.read_file("node~HEAD_0"), secret_head_0);
        }

        // === 子场景 B & C：第二侧 `node~parent of <short> (<subject>)`（含 `/` 清洗与多行首段主题）同时覆盖首次 Revert 与 Continue ===
        {
            let repo = TempGitRepo::new("turret-m12-r6-p002-parent-label", true);
            repo.write_file(".gitignore", b"node~*\n");
            repo.write_file("a.txt", b"a0\n");
            repo.write_file("node", b"regular file node from c0\n");
            repo.git_ok(&["add", ".gitignore", "a.txt", "node"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base file node"]);

            repo.write_file("a.txt", b"a1\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1 modify a.txt"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["rm", "node"]);
            repo.git_ok(&[
                "commit",
                "-m",
                "feat/rm drop node\nsecond line in first paragraph\n\nbody line",
            ]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            let c2_short = repo.git_stdout(&["rev-parse", "--short", &c2_oid]).trim().to_string();

            repo.write_file("a.txt", b"a3\n");
            repo.write_file("node/inner", b"dir node/inner in c3\n");
            repo.git_ok(&["add", "a.txt", "node/inner"]);
            repo.git_ok(&["commit", "-m", "feat: c3 add dir node/inner"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let expected_derived_name = format!("node~parent of {c2_short} (feat_rm drop node)");
            let secret_parent_derived = b"PRECIOUS_IGNORED_PARENT_LABEL_FILE\n";
            repo.write_file(&expected_derived_name, secret_parent_derived);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap_first) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo B");
            let idx_first_before = fs::read(repo.path().join(".git").join("index")).expect("idx");

            // 1. 首次 Revert 必须精确保护第二侧派生文件名 `node~parent of <short> (feat_rm drop node)`
            let first_err = crate::commands::repo_revert_commit_in_state(
                &app_state,
                RevertCommitRequest {
                    repo_id: snap_first.repo_id.clone(),
                    target_commit_oid: c2_oid.clone(),
                    mainline: None,
                    no_commit: false,
                    expected_head_oid: c3_oid.clone(),
                    operation_id: "op-r6-p002-first-revert-parent-label".to_string(),
                    expected_state_version: snap_first.state_version,
                },
            )
            .await
            .expect_err("First Revert MUST block overwriting ignored parent-label derived file");
            assert_eq!(first_err.code, AppErrorCode::RepoConflict);
            let first_d = first_err.details.as_ref().expect("first details");
            assert_eq!(
                first_d["reason"],
                "revert_would_overwrite_untracked_or_ignored"
            );
            assert!(
                first_d["conflictingPaths"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v == &expected_derived_name)),
                "first revert conflictingPaths MUST report {expected_derived_name}: {first_d:?}"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx after first"),
                idx_first_before
            );
            assert_eq!(repo.read_file(&expected_derived_name), secret_parent_derived);

            // 2. 启动多提交 Revert（C1 暂停），解决 C1 后继续执行 Continue -> 必须保护 `node~parent of <short> (feat_rm drop node)`
            let multi_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("run multi revert B");
            assert!(!multi_out.status.success(), "must pause on C1 conflict");
            repo.write_file("a.txt", b"a-resolved-b\n");
            repo.git_ok(&["add", "a.txt"]);

            let idx_cont_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
            let todo_cont_before =
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo");
            let snap_cont = handle.refresh_snapshot(None).await.expect("refresh cont");

            let cont_err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap_cont.repo_id.clone(),
                    operation_id: "op-r6-p002-cont-parent-label".to_string(),
                    expected_state_version: snap_cont.state_version,
                    expected_index_version: Some(snap_cont.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST block overwriting ignored parent-label derived file");
            assert_eq!(cont_err.code, AppErrorCode::RepoConflict);
            let cont_d = cont_err.details.as_ref().expect("cont details");
            assert_eq!(
                cont_d["reason"],
                "revert_continue_would_overwrite_untracked_or_ignored"
            );
            assert!(
                cont_d["conflictingPaths"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v == &expected_derived_name)),
                "continue conflictingPaths MUST report {expected_derived_name}: {cont_d:?}"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx cont after"),
                idx_cont_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo"),
                todo_cont_before
            );
            assert_eq!(repo.read_file(&expected_derived_name), secret_parent_derived);

            // 3. 移除该 ignored 文件后 Continue 执行，实证真实 Git 写入的文件名与我们预测的字节完全一致
            fs::remove_file(repo.path().join(&expected_derived_name)).expect("rm derived ignored");
            let snap_go = handle.refresh_snapshot(None).await.expect("refresh go");
            let go_resp = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap_go.repo_id.clone(),
                    operation_id: "op-r6-p002-cont-proceed-verify-name".to_string(),
                    expected_state_version: snap_go.state_version,
                    expected_index_version: Some(snap_go.index_version),
                },
            )
            .await
            .expect("Continue without ignored file MUST proceed and hit C2 D/F conflict");
            assert!(go_resp.has_conflicts);
            assert_eq!(
                repo.read_file(&expected_derived_name),
                b"regular file node from c0\n",
                "real Git MUST write exact predicted derived filename {expected_derived_name}"
            );
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R5-P0-03：启用 `restoreIndex=true` 执行 Stash Apply / Pop 且写前 Index 相对 HEAD 存在未提交改动时，
/// 必须在启动 `git stash apply --index` 前拒绝执行，确保互不相干文件 `f.txt` 的独有暂存内容 B、
/// 工作区 C 与目标 Stash OID 全部原样保留，且不误拒 `restoreIndex=false` 或不含暂存变更的 Stash。
#[test]
fn r6_p0_03_stash_apply_and_pop_restore_index_preserve_existing_unique_staged_changes() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p003-idx-loss", true);
        repo.write_file("f.txt", b"A\n");
        repo.write_file("g.txt", b"X\n");
        repo.git_ok(&["add", "f.txt", "g.txt"]);
        repo.git_ok(&["commit", "-m", "feat: base f.txt=A g.txt=X"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r6-p003-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // Stash 1：包含已暂存的 `g.txt` 修改（b_tree != i_tree）
        repo.write_file("g.txt", b"Y-staged\n");
        repo.git_ok(&["add", "g.txt"]);
        let snap_s1 = handle.refresh_snapshot(None).await.expect("refresh s1");
        let saved_s1 = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_s1.repo_id.clone(),
                message: Some("R6-P0-03 staged g.txt".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r6-p003-save-s1".to_string(),
                expected_state_version: snap_s1.state_version,
                expected_index_version: snap_s1.index_version,
            },
        )
        .await
        .expect("save stash s1");
        let stash_oid_with_idx = saved_s1.created_stash_oid.expect("s1 oid");

        // Stash 2：仅包含未暂存的 `g.txt` 修改（b_tree == i_tree，Git 不会进入内部 reset_head 分支）
        repo.write_file("g.txt", b"Z-unstaged\n");
        let snap_s2 = handle.refresh_snapshot(None).await.expect("refresh s2");
        let saved_s2 = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_s2.repo_id.clone(),
                message: Some("R6-P0-03 unstaged g.txt".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r6-p003-save-s2".to_string(),
                expected_state_version: snap_s2.state_version,
                expected_index_version: snap_s2.index_version,
            },
        )
        .await
        .expect("save stash s2");
        let stash_oid_no_idx = saved_s2.created_stash_oid.expect("s2 oid");

        // 构造用户部分暂存状态：`f.txt` HEAD=A、Index=B、工作区=C（与 `g.txt` 互不相干）
        repo.write_file("f.txt", b"B\n");
        repo.git_ok(&["add", "f.txt"]);
        repo.write_file("f.txt", b"C\n");

        let snap_dirty = handle.refresh_snapshot(None).await.expect("refresh dirty");

        // 1. Apply(`restoreIndex=true`) 目标为含暂存变更的 Stash 1 -> 必须在启动 Git 前拒绝，保留 B、C 与 Stash 1
        let apply_err = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_dirty.repo_id.clone(),
                expected_stash_oid: stash_oid_with_idx.clone(),
                restore_index: true,
                operation_id: "op-r6-p003-apply-restore-idx-blocked".to_string(),
                expected_state_version: snap_dirty.state_version,
                expected_index_version: snap_dirty.index_version,
            },
        )
        .await
        .expect_err("Apply(restoreIndex=true) with dirty Index MUST reject before git reset_head");
        assert_eq!(apply_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            apply_err.details.as_ref().expect("apply details")["reason"],
            "stash_apply_restore_index_with_dirty_index_blocked"
        );
        assert_eq!(repo.git_stdout(&["show", ":f.txt"]), "B\n");
        assert_eq!(repo.read_file("f.txt"), b"C\n");
        assert_eq!(repo.read_file("g.txt"), b"X\n");

        // 2. Pop(`restoreIndex=true`) 目标为含暂存变更的 Stash 1 -> 同样写前拒绝，保留 B、C 与 Stash 1
        let snap_pop = handle.latest_snapshot();
        let pop_err = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_pop.repo_id.clone(),
                expected_stash_oid: stash_oid_with_idx.clone(),
                restore_index: true,
                operation_id: "op-r6-p003-pop-restore-idx-blocked".to_string(),
                expected_state_version: snap_pop.state_version,
                expected_index_version: snap_pop.index_version,
            },
        )
        .await
        .expect_err("Pop(restoreIndex=true) with dirty Index MUST reject before git reset_head");
        assert_eq!(pop_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            pop_err.details.as_ref().expect("pop details")["reason"],
            "stash_apply_restore_index_with_dirty_index_blocked"
        );
        assert_eq!(repo.git_stdout(&["show", ":f.txt"]), "B\n");
        assert_eq!(repo.read_file("f.txt"), b"C\n");
        assert_eq!(repo.read_file("g.txt"), b"X\n");

        let list_mid = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_dirty.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes mid");
        assert!(
            list_mid
                .stashes
                .iter()
                .any(|s| s.stash_oid == stash_oid_with_idx),
            "target stash_oid_with_idx MUST remain preserved"
        );

        // 3. 正向对照：对不含暂存变更的 Stash 2（`b_tree == i_tree`）启用 `restoreIndex=true` Apply -> Git 不重置 Index，必须放行并完整保留 B 与 C
        let snap_s2_apply = handle.latest_snapshot();
        let ok_s2 = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_s2_apply.repo_id.clone(),
                expected_stash_oid: stash_oid_no_idx,
                restore_index: true,
                operation_id: "op-r6-p003-apply-no-idx-stash-ok".to_string(),
                expected_state_version: snap_s2_apply.state_version,
                expected_index_version: snap_s2_apply.index_version,
            },
        )
        .await
        .expect("Apply(restoreIndex=true) on stash without index changes MUST succeed");
        assert!(!ok_s2.has_conflicts);
        assert_eq!(repo.git_stdout(&["show", ":f.txt"]), "B\n");
        assert_eq!(repo.read_file("f.txt"), b"C\n");
        assert_eq!(repo.read_file("g.txt"), b"Z-unstaged\n");

        // 4. 正向对照：对 Stash 1 改用 `restoreIndex=false` Apply（先还原 `g.txt` 为 X）-> 必须成功并保留 B 与 C
        repo.write_file("g.txt", b"X\n");
        let snap_s1_no_idx = handle.refresh_snapshot(None).await.expect("refresh s1 no idx");
        let ok_s1_no_idx = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_s1_no_idx.repo_id.clone(),
                expected_stash_oid: stash_oid_with_idx,
                restore_index: false,
                operation_id: "op-r6-p003-apply-restore-false-ok".to_string(),
                expected_state_version: snap_s1_no_idx.state_version,
                expected_index_version: snap_s1_no_idx.index_version,
            },
        )
        .await
        .expect("Apply(restoreIndex=false) MUST preserve pre-existing staged B and succeed");
        assert!(!ok_s1_no_idx.has_conflicts);
        assert_eq!(repo.git_stdout(&["show", ":f.txt"]), "B\n");
        assert_eq!(repo.read_file("f.txt"), b"C\n");
        assert_eq!(repo.read_file("g.txt"), b"Y-staged\n");

        d0.assert_decoy_untouched();
    });
}

/// W3A-R5-P1-01：Git 2.44（严格拒绝 `merge-tree` 传入裸树 OID）与本机 Git 2.45+ 版本矩阵回归：
/// 覆盖普通 Stash Apply / Pop、多提交（3 提交链式）Revert Continue 与根提交 Revert，
/// 并通过负向自检证明 2.44 模拟包装器确实拦截裸树 OID，且全流程每次 `merge-tree` 均仅传入合法提交对象。
#[test]
fn r6_p1_01_merge_tree_simulation_compatible_with_git_2_44_and_2_45_plus_matrix() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r6-p101-d0");

        // 先对 Git 2.44 模拟包装器执行负向自检：直接向 `merge-tree` 传树 OID 必须返回 128 (`not something we can merge`)
        let sim_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p101-git244-bin");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let sim_exe = sim_dir
            .path()
            .join(if is_windows { "git.exe" } else { "git" });
        let mt_log = sim_dir.path().join("merge_tree_calls.log");
        fs::write(
            &sim_exe,
            build_cross_platform_git_244_merge_tree_sim_binary_bytes(),
        )
        .expect("write git244 sim exe");
        platform::set_executable_permissions(&sim_exe).expect("chmod git244 sim exe");

        let probe_repo = TempGitRepo::new("turret-m12-r6-p101-selfcheck", true);
        let real_git = probe_repo.env_state.resolve_git_program(None);
        fs::write(
            sim_dir.path().join("git244_sim.cfg"),
            format!("{real_git}\n{}\n", mt_log.display()),
        )
        .expect("write git244_sim.cfg");

        probe_repo.write_file("x.txt", b"v1\n");
        probe_repo.git_ok(&["add", "x.txt"]);
        probe_repo.git_ok(&["commit", "-m", "c1"]);
        let c1 = probe_repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        let t1 = probe_repo
            .git_stdout(&["rev-parse", "HEAD^{tree}"])
            .trim()
            .to_string();
        let mut neg_cmd = std::process::Command::new(&sim_exe);
        neg_cmd.current_dir(probe_repo.path()).args([
            "merge-tree",
            "--write-tree",
            "--no-messages",
            "--name-only",
            "-z",
            &format!("--merge-base={c1}"),
            &t1,
            &c1,
        ]);
        for (k, v) in probe_repo.isolated_git_envs() {
            neg_cmd.env(k, v);
        }
        let neg_out = neg_cmd.output().expect("run negative tree check on git244 sim");
        assert_eq!(
            neg_out.status.code(),
            Some(128),
            "Git 2.44 simulator MUST reject raw tree OID with exit code 128"
        );
        assert!(
            String::from_utf8_lossy(&neg_out.stderr).contains("not something we can merge"),
            "Git 2.44 simulator stderr mismatch: {}",
            String::from_utf8_lossy(&neg_out.stderr)
        );

        // 版本矩阵：依次在模拟 Git 2.44 与本机 Git (2.45+) 下完整跑通 Apply / Pop / 多提交 Continue / 根提交 Revert
        for use_git_244_sim in [true, false] {
            let tag = if use_git_244_sim { "git244" } else { "host245plus" };
            let _ = fs::write(&mt_log, b"");

            let repo = TempGitRepo::new(&format!("turret-m12-r6-p101-{tag}"), true);
            repo.write_file("a.txt", b"a0\n");
            repo.write_file("b.txt", b"b0\n");
            repo.write_file("c.txt", b"c0\n");
            repo.git_ok(&["add", "a.txt", "b.txt", "c.txt"]);
            repo.git_ok(&["commit", "-m", "feat: root c0"]);

            let env_state = if use_git_244_sim {
                EnvFixState::with_prepended_path_for_test(sim_dir.path().to_path_buf())
            } else {
                repo.env_state.clone()
            };
            let mgr = RepoManager::new_with_data_dir(env_state, &d0.active_dir);
            mgr.set_git_env_overrides(repo.isolated_git_envs());
            let (handle, _) = mgr
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open matrix repo");

            // 1. 普通 Stash Apply 与 Pop
            repo.write_file("b.txt", b"b-stashed-1\n");
            let snap_s1 = handle.refresh_snapshot(None).await.expect("refresh s1");
            let s1 = stash_save(
                &handle,
                StashSaveRequest {
                    repo_id: snap_s1.repo_id.clone(),
                    message: Some(format!("{tag} apply stash")),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: format!("op-r6-p101-{tag}-save1"),
                    expected_state_version: snap_s1.state_version,
                    expected_index_version: snap_s1.index_version,
                },
                None,
            )
            .await
            .expect("save s1")
            .created_stash_oid
            .expect("s1 oid");

            let snap_ap = handle.latest_snapshot();
            let ap_ok = stash_apply(
                &handle,
                StashApplyRequest {
                    repo_id: snap_ap.repo_id.clone(),
                    expected_stash_oid: s1.clone(),
                    restore_index: false,
                    operation_id: format!("op-r6-p101-{tag}-apply"),
                    expected_state_version: snap_ap.state_version,
                    expected_index_version: snap_ap.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|err| panic!("[{tag}] normal Stash Apply MUST succeed: {err:?}"));
            assert!(!ap_ok.has_conflicts);
            assert_eq!(repo.read_file("b.txt"), b"b-stashed-1\n");

            repo.git_ok(&["checkout", "--", "b.txt"]);
            let snap_pop = handle.refresh_snapshot(None).await.expect("refresh pop");
            let pop_ok = stash_pop(
                &handle,
                StashPopRequest {
                    repo_id: snap_pop.repo_id.clone(),
                    expected_stash_oid: s1,
                    restore_index: false,
                    operation_id: format!("op-r6-p101-{tag}-pop"),
                    expected_state_version: snap_pop.state_version,
                    expected_index_version: snap_pop.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|err| panic!("[{tag}] normal Stash Pop MUST succeed: {err:?}"));
            assert!(!pop_ok.has_conflicts);
            assert!(pop_ok.stash_dropped);
            assert_eq!(repo.read_file("b.txt"), b"b-stashed-1\n");

            repo.git_ok(&["checkout", "--", "b.txt"]);

            // 2. 多提交 Revert Continue（3 提交链：C1 冲突解决后依次继续 C2、C3，覆盖循环迭代中 result_tree -> temp commit）
            repo.write_file("a.txt", b"a1\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("b.txt", b"b2\n");
            repo.git_ok(&["add", "b.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("c.txt", b"c3\n");
            repo.git_ok(&["add", "c.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c3"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a4-conflict\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c4 conflict a.txt"]);

            let multi_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid, &c3_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start 3-commit revert");
            assert!(!multi_out.status.success(), "must pause on C1");

            repo.write_file("a.txt", b"a-resolved\n");
            repo.git_ok(&["add", "a.txt"]);
            let snap_cont = handle.refresh_snapshot(None).await.expect("refresh cont");
            let cont_ok = revert_continue(
                &handle,
                RevertContinueRequest {
                    repo_id: snap_cont.repo_id.clone(),
                    operation_id: format!("op-r6-p101-{tag}-continue"),
                    expected_state_version: snap_cont.state_version,
                    expected_index_version: Some(snap_cont.index_version),
                },
                None,
            )
            .await
            .unwrap_or_else(|err| {
                panic!("[{tag}] multi-commit Revert Continue MUST succeed: {err:?}")
            });
            assert!(!cont_ok.has_conflicts);
            assert_eq!(cont_ok.snapshot.operation_kind, RepoOperationKind::None);
            assert_eq!(repo.read_file("a.txt"), b"a-resolved\n");
            assert_eq!(repo.read_file("b.txt"), b"b0\n");
            assert_eq!(repo.read_file("c.txt"), b"c0\n");

            // 3. 根提交 Revert（compare_base 为空树 -> 同样在隔离 ODB 包装为临时提交）
            let root_repo = TempGitRepo::new(&format!("turret-m12-r6-p101-root-{tag}"), true);
            root_repo.write_file("r.txt", b"root\n");
            root_repo.git_ok(&["add", "r.txt"]);
            root_repo.git_ok(&["commit", "-m", "feat: root commit"]);
            let root_oid = root_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();
            root_repo.write_file("extra.txt", b"extra\n");
            root_repo.git_ok(&["add", "extra.txt"]);
            root_repo.git_ok(&["commit", "-m", "feat: extra commit"]);
            let head_oid = root_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();

            let (root_handle, root_snap) = mgr
                .open_repo_handle(root_repo.path(), None)
                .await
                .expect("open root repo");
            let root_rev = revert_commit(
                &root_handle,
                RevertCommitRequest {
                    repo_id: root_snap.repo_id.clone(),
                    target_commit_oid: root_oid,
                    mainline: None,
                    no_commit: false,
                    expected_head_oid: head_oid,
                    operation_id: format!("op-r6-p101-{tag}-root-revert"),
                    expected_state_version: root_snap.state_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|err| panic!("[{tag}] root commit Revert MUST succeed: {err:?}"));
            assert!(!root_rev.has_conflicts);
            assert!(!root_repo.path().join("r.txt").exists());
            assert_eq!(root_repo.read_file("extra.txt"), b"extra\n");

            if use_git_244_sim {
                let log_content = fs::read_to_string(&mt_log).expect("read merge_tree_calls.log");
                let ok_lines: Vec<&str> = log_content.lines().filter(|l| !l.trim().is_empty()).collect();
                assert!(
                    ok_lines.len() >= 5,
                    "Git 2.44 sim MUST have intercepted all Apply/Pop/Continue(2 steps)/RootRevert merge-tree calls, got: {ok_lines:?}"
                );
                for line in &ok_lines {
                    assert!(
                        line.starts_with("OK base=commit side1=commit side2=commit"),
                        "every merge-tree call MUST pass commit objects on Git 2.44, got: {line}"
                    );
                }
            }
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R5-P1-02：`*.txt -text filter=dos`（CRLF→LF clean filter）干净工作区不再被 CRLF 候选分支永久误拒，
/// Hard Reset 可正常回退其他文件；同时真实内容修改、`before_spawn` 原始字节篡改及无 clean filter 的 `-text` CRLF 修改仍严格拒绝。
#[test]
fn r6_p1_02_hard_reset_allows_clean_crlf_filter_with_unset_text_and_blocks_real_changes() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p102-dos-filter", true);
        let bin_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p102-dos-bin");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let filter_bin = bin_dir
            .path()
            .join(if is_windows { "dos-filter.exe" } else { "dos-filter" });
        fs::write(&filter_bin, build_cross_platform_dos_filter_binary_bytes())
            .expect("write dos-filter");
        platform::set_executable_permissions(&filter_bin).expect("chmod dos-filter");
        let bin_str = filter_bin.to_string_lossy().replace('\\', "/");

        repo.git_ok(&[
            "config",
            "--local",
            "filter.dos.clean",
            &format!("\"{bin_str}\" --clean"),
        ]);
        repo.git_ok(&[
            "config",
            "--local",
            "filter.dos.smudge",
            &format!("\"{bin_str}\" --smudge"),
        ]);
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);

        repo.write_file(".gitattributes", b"*.txt -text filter=dos\n*.bin -text\n");
        repo.write_file("notes.txt", b"a\r\n");
        repo.write_file("raw.bin", b"x\n");
        repo.write_file("other.md", b"v1\n");
        repo.git_ok(&["add", ".gitattributes", "notes.txt", "raw.bin", "other.md"]);
        repo.git_ok(&["commit", "-m", "feat: c1 with -text filter=dos"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 实证：Index 保存 LF（`a\n`），工作区保存 CRLF（`a\r\n`），且 Git 认定工作区完全干净
        assert_eq!(repo.git_stdout(&["show", ":notes.txt"]), "a\n");
        assert_eq!(repo.read_file("notes.txt"), b"a\r\n");
        assert!(
            repo.git_stdout(&["status", "--porcelain"]).trim().is_empty(),
            "repo with -text filter=dos MUST be clean"
        );

        // c2 仅改动 other.md
        repo.write_file("other.md", b"v2\n");
        repo.git_ok(&["add", "other.md"]);
        repo.git_ok(&["commit", "-m", "docs: c2 update other.md"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r6-p102-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap_c2) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open dos-filter repo");
        let token = handle.session_token();

        // 1. 正向：干净工作区执行 Hard Reset 回退 other.md 到 C1 -> 必须放行成功！
        let ok_reset = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_c2.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r6-p102-clean-dos-filter-ok".to_string(),
                expected_state_version: snap_c2.state_version,
                expected_index_version: snap_c2.index_version,
            },
        )
        .await
        .expect("Hard Reset on clean -text filter=dos working tree MUST succeed");
        assert_eq!(ok_reset.new_head_oid, c1_oid);
        assert_eq!(repo.read_file("other.md"), b"v1\n");
        assert_eq!(repo.read_file("notes.txt"), b"a\r\n");

        // 回到 C2 并确认干净
        repo.git_ok(&["reset", "--hard", &c2_oid]);
        assert_eq!(repo.read_file("notes.txt"), b"a\r\n");
        assert!(repo.git_stdout(&["status", "--porcelain"]).trim().is_empty());

        // 2. 反向：确认后真实修改 notes.txt（`a\r\n` -> `b\r\n`）-> 必须拦截并保留修改
        let snap_mod = handle.refresh_snapshot(None).await.expect("refresh mod");
        repo.write_file("notes.txt", b"b\r\n");
        let err_mod = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_mod.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r6-p102-modified-dos-blocked".to_string(),
                expected_state_version: snap_mod.state_version,
                expected_index_version: snap_mod.index_version,
            },
        )
        .await
        .expect_err("Hard Reset MUST reject real modification to filter=dos file");
        assert_eq!(err_mod.code, AppErrorCode::StaleState);
        assert_eq!(
            err_mod.details.as_ref().expect("mod details")["reason"],
            "hard_reset_worktree_changed_after_confirm"
        );
        assert_eq!(repo.read_file("notes.txt"), b"b\r\n");
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

        // 3. 反向：恢复干净后在 `before_spawn` 晚到篡改 `notes.txt` 原始字节 -> 独立原始字节指纹必须拦截
        repo.write_file("notes.txt", b"a\r\n");
        let snap_late = handle.refresh_snapshot(None).await.expect("refresh late");
        let rp = repo.path().to_path_buf();
        let err_late = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap_late.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r6-p102-late-dos-blocked".to_string(),
                expected_state_version: snap_late.state_version,
                expected_index_version: snap_late.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(rp.join("notes.txt"), b"a\n").expect("tamper notes.txt raw bytes");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("before_spawn raw byte tampering of filter=dos file MUST be blocked");
        assert_eq!(err_late.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("notes.txt"), b"a\n");
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

        // 4. 反向：无有效 clean filter 的 `*.bin -text` 经 `--assume-unchanged` 绕过 `git status` 进入 CRLF 候选分支
        //    （Index=`x\n`、工作区=`x\r\n`）-> 必须继续以 `hard_reset_crlf_change_without_text_attr` 拒绝
        repo.write_file("notes.txt", b"a\r\n");
        repo.write_file("raw.bin", b"x\r\n");
        repo.git_ok(&["update-index", "--assume-unchanged", "raw.bin"]);
        assert!(
            repo.git_stdout(&["status", "--porcelain"]).trim().is_empty(),
            "assume-unchanged raw.bin should appear clean to git status to exercise Step 4 CRLF guard"
        );
        let snap_bin = handle.refresh_snapshot(None).await.expect("refresh bin");
        let err_bin = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_bin.repo_id.clone(),
                target_commit_oid: c1_oid,
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r6-p102-unset-text-no-filter-blocked".to_string(),
                expected_state_version: snap_bin.state_version,
                expected_index_version: snap_bin.index_version,
            },
        )
        .await
        .expect_err("CRLF change on -text file without clean filter MUST stay blocked");
        assert_eq!(err_bin.code, AppErrorCode::StaleState);
        assert_eq!(
            err_bin.details.as_ref().expect("bin details")["reason"],
            "hard_reset_crlf_change_without_text_attr"
        );
        assert_eq!(repo.read_file("raw.bin"), b"x\r\n");
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

        d0.assert_decoy_untouched();
    });
}
