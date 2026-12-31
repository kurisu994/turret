//! M1.2 Wave 3A 第 7 轮最终收口精准回归测试（清零第 6 轮复审全部 11 项缺陷 + Git >= 2.40 正式产品基线）：
//! - W3A-R5-P1-01：断言 Turret 最低支持 Git >= 2.40 的正式基线常量声明；
//! - W3A-R5-P0-02：Revert 提交主题空白判定严格对齐 Git `ctype.c`（不含 `0x0b`/`0x0c`），并在非 Windows 实证 `\x0c\ndrop node\n` 冲突派生文件名保护；
//! - W3A-R5-P1-02：Hard Reset 不再因 `check-attr` 文本歧义误拒合法具名过滤器 `filter=set`；
//! - W3A-R6-P0-01：Revert Abort（多提交与单提交）保护目标树碰撞的 ignored / untracked 与嵌套 Git 仓库，拒绝时保持冲突态与 Sequencer 完整；
//! - W3A-R6-P0-02：Stash Save 写前识别 `assume-unchanged` / `skip-worktree` 隐藏修改并拒绝，避免内部 Hard Reset 销毁独有改动；
//! - W3A-R6-P0-03：多步 Revert Continue 当中间步或当前步修改 `.gitattributes` 且仍有后续步骤时保守 fail-closed 拒绝，防止属性脱节漏检覆盖；
//! - W3A-R6-P0-04：Hard Reset 遇 `text=auto` 含独立 CR（`a\rb\n` -> `a\rb\r\n`）时统一以 Git 原生 `hash-object --path` 判定，拒绝放过真实内容修改；
//! - W3A-R6-P1-01：多提交 Revert Continue 按实际父提交数判断 `mainline`，放行合法 `-m 1` 合并提交+普通单父提交混合序列并继续拒绝越界 `mainline`；
//! - W3A-R6-P1-02：`RepoManager::resolve_bookmark_data_dir` 未配置目录的回退分支先释放互斥锁守卫，不再于 Rust 2021 `if let` 作用域下自锁；
//! - W3A-R6-P1-03：强推禁止含嵌入式明文凭据 / HTTP(S) 用户信息的 URL 进入 `-c remote.<name>.pushurl=<url>` 与 `GIT_TRACE2_EVENT` 日志，保留正常认证路径；
//! - W3A-R6-P1-05：Stash Save 在 `keepIndex=true` 且写前 Index 为空树时写前拒绝以保留原暂存删除状态，并在非空场景验证写后 Index 树一致性。

use super::*;
use crate::git::cli_writer::stash_save::{stash_save_with_hooks, StashSaveTestHooks};
use crate::git::cli_writer::sync_force_push::build_safe_force_push_with_lease_git_args;
use crate::git::cli_writer::wave3a_merge_sim::{
    extract_git_commit_subject_bytes, MIN_SUPPORTED_GIT_VERSION,
    MIN_SUPPORTED_GIT_VERSION_MAJOR_MINOR,
};
use crate::ipc::{
    ForcePushWithLeaseRequest, ResetCommitRequest, ResetMode, RevertAbortRequest,
    RevertCommitRequest, RevertContinueRequest, StashListRequest, StashSaveRequest, SyncAuthMode,
};
use crate::ipc_m12::push_url_contains_embedded_credentials;
use std::sync::mpsc;
use std::time::Duration;

/// 编译零依赖跨平台 DOS 换行 clean/smudge 过滤器辅助程序（供 `filter=set` 回归复现，零平台 `#[cfg]`）
fn build_r7_dos_filter_binary_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-r7-dos-filter-build");
        let src_path = build_dir.path().join("dos_filter_r7.rs");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let out_path = build_dir
            .path()
            .join(if is_windows { "dos-filter-r7.exe" } else { "dos-filter-r7" });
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
        fs::write(&src_path, source).expect("write dos_filter_r7.rs");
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
            .expect("compile r7 dos filter");
        assert!(status.success(), "compiling r7 dos filter failed");
        fs::read(&out_path).expect("read compiled r7 dos filter")
    })
}

/// W3A-R5-P1-01：验证 Turret 在非冻结源码中正式声明最低支持 Git >= 2.40
#[test]
fn r7_min_supported_git_version_boundary_is_2_40() {
    assert_eq!(MIN_SUPPORTED_GIT_VERSION, "2.40.0");
    assert_eq!(MIN_SUPPORTED_GIT_VERSION_MAJOR_MINOR, (2, 40));
}

/// W3A-R5-P0-02：Revert 提交主题空白判定严格对齐 Git `ctype.c`（仅 `' '`/`'\t'`/`'\r'`/`'\n'`，不含 `0x0b`/`0x0c`），
/// 在非 Windows 上实证 `\x0c\ndrop node\n` 冲突派生路径 `node~parent of <short> (\x0c)` 被首次 Revert 与多提交 Continue 精确保护。
#[test]
fn r7_p0_02_revert_subject_whitespace_matches_git_and_protects_formfeed_derived_path() {
    // 1. 全平台纯字节契约断言：0x0b (\v) 与 0x0c (\f) 绝不视为空白行；空格/制表/CR 仍视为空白行
    assert_eq!(
        extract_git_commit_subject_bytes(b"\x0c\ndrop node\n"),
        b"\x0c"
    );
    assert_eq!(
        extract_git_commit_subject_bytes(b"\x0b\ndrop node\n"),
        b"\x0b"
    );
    assert_eq!(
        extract_git_commit_subject_bytes(b" \t\r\n  drop node  \nbody\n"),
        b"  drop node  "
    );
    assert_eq!(
        extract_git_commit_subject_bytes(b"drop node\r\nsecond\n"),
        b"drop node\r"
    );

    // Windows NTFS 禁止在普通文件名中使用控制字符 0x0c，仅在允许该文件名的系统上运行真实磁盘派生文件端到端复现
    if platform::current_platform() == PlatformTarget::Windows {
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r7-p002-d0");
        let repo = TempGitRepo::new("turret-m12-r7-p002-ff", true);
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
        let msg_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p002-msg");
        let msg_file = msg_dir.path().join("msg.bin");
        fs::write(&msg_file, b"\x0c\ndrop node\n").expect("write raw formfeed commit msg");
        let msg_path_str = msg_file.to_string_lossy().into_owned();
        repo.git_ok(&["commit", "--cleanup=verbatim", "-F", &msg_path_str]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        let c2_short = repo
            .git_stdout(&["rev-parse", "--short", &c2_oid])
            .trim()
            .to_string();

        repo.write_file("a.txt", b"a3\n");
        repo.write_file("node/inner", b"dir node/inner in c3\n");
        repo.git_ok(&["add", "a.txt", "node/inner"]);
        repo.git_ok(&["commit", "-m", "feat: c3 add dir node/inner"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let expected_derived_name = format!("node~parent of {c2_short} (\x0c)");
        let secret_ff_ignored = b"PRECIOUS_FORMFEED_IGNORED_SECRET\n";
        repo.write_file(&expected_derived_name, secret_ff_ignored);

        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap_first) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open ff repo");
        let idx_before_first = fs::read(repo.path().join(".git").join("index")).expect("idx");

        // 1. 首次 Revert 必须拦截并保护 `node~parent of <short> (\x0c)`
        let first_err = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap_first.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                mainline: None,
                no_commit: false,
                expected_head_oid: c3_oid.clone(),
                operation_id: "op-r7-p002-first-ff".to_string(),
                expected_state_version: snap_first.state_version,
            },
        )
        .await
        .expect_err("First Revert MUST protect formfeed-subject derived ignored file");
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
            "first revert conflictingPaths MUST include formfeed derived path: {first_d:?}"
        );
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
        assert_eq!(
            fs::read(repo.path().join(".git").join("index")).expect("idx after first"),
            idx_before_first
        );
        assert_eq!(repo.read_file(&expected_derived_name), secret_ff_ignored);

        // 2. 多提交 Continue 同样必须保护 `node~parent of <short> (\x0c)`
        let multi_out = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["revert", "--no-edit", &c1_oid, &c2_oid],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("run multi revert ff");
        assert!(!multi_out.status.success(), "must pause on C1 conflict");
        repo.write_file("a.txt", b"a-resolved-ff\n");
        repo.git_ok(&["add", "a.txt"]);

        let idx_cont_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
        let todo_cont_before =
            fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo");
        let snap_cont = handle.refresh_snapshot(None).await.expect("refresh cont");

        let cont_err = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap_cont.repo_id.clone(),
                operation_id: "op-r7-p002-cont-ff".to_string(),
                expected_state_version: snap_cont.state_version,
                expected_index_version: Some(snap_cont.index_version),
            },
        )
        .await
        .expect_err("Revert Continue MUST protect formfeed-subject derived ignored file");
        assert_eq!(cont_err.code, AppErrorCode::RepoConflict);
        let cont_d = cont_err.details.as_ref().expect("cont details");
        assert_eq!(
            cont_d["reason"],
            "revert_continue_would_overwrite_untracked_or_ignored"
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
        assert_eq!(repo.read_file(&expected_derived_name), secret_ff_ignored);

        // 3. 移除该 ignored 文件后 Continue 成功推进到 C2 冲突，实证 Git 实际写入的文件名与预测逐字节一致
        fs::remove_file(repo.path().join(&expected_derived_name)).expect("rm ff ignored");
        let snap_go = handle.refresh_snapshot(None).await.expect("refresh go");
        let resp = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap_go.repo_id.clone(),
                operation_id: "op-r7-p002-cont-ff-go".to_string(),
                expected_state_version: snap_go.state_version,
                expected_index_version: Some(snap_go.index_version),
            },
        )
        .await
        .expect("Continue without ignored file MUST proceed to C2 conflict");
        assert!(resp.has_conflicts);
        assert_eq!(
            repo.read_file(&expected_derived_name),
            b"regular file node from c0\n",
            "real Git MUST write exact formfeed derived filename"
        );

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-01：Revert Abort（多提交 `sequencer/head` 与单提交 `HEAD`）必须保护目标树将恢复路径上已存在的 ignored / untracked 与嵌套 Git 仓库，
/// 拒绝时保持原冲突态、HEAD、Index、`REVERT_HEAD`、`sequencer/*` 与本地文件零变动；移除冲突文件后可正常中止。
#[test]
fn r7_p0_01_revert_abort_protects_ignored_and_nested_repo_paths() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r7-p001-d0");

        // === 子场景 A：多提交 Revert，第 1 步删除强制跟踪的 `local.ign` 并提交，第 2 步冲突后重新生成本地 `local.ign` ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p001-multi", true);
            repo.write_file(".gitignore", b"local.ign\n");
            repo.write_file("a.txt", b"a0\n");
            repo.git_ok(&["add", ".gitignore", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("local.ign", b"tracked-in-c1\n");
            repo.git_ok(&["add", "-f", "local.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c1 force-track local.ign"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a2\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2 modify a.txt"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a3\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c3 modify a.txt again"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            // 启动多提交 Revert：C1 自动删除 `local.ign` 并提交，C2 在 `a.txt` 发生冲突暂停
            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("run multi revert for abort test");
            assert!(!rev_out.status.success(), "must pause on C2 conflict");
            assert!(!repo.path().join("local.ign").exists());
            let head_mid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            assert_ne!(head_mid, c3_oid, "step 1 should have created a revert commit");

            // 程序重新生成包含本地机密配置的 ignored `local.ign`
            let local_secret = b"LOCAL_RUNTIME_SECRET_CONFIG=1\n";
            repo.write_file("local.ign", local_secret);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open multi abort repo");
            assert_eq!(snap.operation_kind, RepoOperationKind::Reverting);

            let idx_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
            let rev_head_before =
                fs::read(repo.path().join(".git").join("REVERT_HEAD")).expect("REVERT_HEAD");
            let seq_head_before =
                fs::read(repo.path().join(".git").join("sequencer").join("head")).expect("seq/head");
            let seq_todo_before =
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("seq/todo");

            let abort_err = crate::commands::repo_revert_abort_in_state(
                &app_state,
                RevertAbortRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r7-p001-multi-abort-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Multi-commit Revert Abort MUST block overwriting regenerated ignored local.ign");
            assert_eq!(abort_err.code, AppErrorCode::RepoConflict);
            let details = abort_err.details.as_ref().expect("abort details");
            assert_eq!(
                details["reason"],
                "revert_abort_would_overwrite_untracked_or_ignored"
            );
            assert!(
                details["conflictingPaths"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v == "local.ign")),
                "conflictingPaths MUST list local.ign: {details:?}"
            );

            // 拒绝后 HEAD、Index、REVERT_HEAD、sequencer/* 与本地 ignored 文件必须全部零变动
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), head_mid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx after"),
                idx_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("REVERT_HEAD")).expect("REVERT_HEAD after"),
                rev_head_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("head"))
                    .expect("seq/head after"),
                seq_head_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("todo"))
                    .expect("seq/todo after"),
                seq_todo_before
            );
            assert_eq!(repo.read_file("local.ign"), local_secret);

            // 正向：用户移走 `local.ign` 后 Abort 正常完成并回到 C3
            fs::remove_file(repo.path().join("local.ign")).expect("remove local.ign");
            let snap_ok = handle.refresh_snapshot(None).await.expect("refresh after rm");
            let ok_resp = crate::commands::repo_revert_abort_in_state(
                &app_state,
                RevertAbortRequest {
                    repo_id: snap_ok.repo_id.clone(),
                    operation_id: "op-r7-p001-multi-abort-ok".to_string(),
                    expected_state_version: snap_ok.state_version,
                    expected_index_version: Some(snap_ok.index_version),
                },
            )
            .await
            .expect("Revert Abort after removing ignored local.ign MUST succeed");
            assert!(!ok_resp.has_conflicts);
            assert_eq!(ok_resp.snapshot.operation_kind, RepoOperationKind::None);
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
            assert_eq!(repo.read_file("local.ign"), b"tracked-in-c1\n");
        }

        // === 子场景 B：单提交 Revert（无 `sequencer/head`，恢复目标为当前 `HEAD`）同样必须保护 `local.ign` ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p001-single", true);
            repo.write_file(".gitignore", b"local.ign\n");
            repo.write_file("a.txt", b"a0\n");
            repo.git_ok(&["add", ".gitignore", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("a.txt", b"a1\n");
            repo.write_file("local.ign", b"tracked-single\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["add", "-f", "local.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c1 add local.ign and edit a.txt"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a2\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2 edit a.txt"]);

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("run single revert");
            assert!(!rev_out.status.success(), "single revert must pause on conflict");
            assert!(!repo.path().join(".git").join("sequencer").join("head").exists());
            assert!(repo.path().join(".git").join("REVERT_HEAD").exists());
            assert!(!repo.path().join("local.ign").exists());

            let single_secret = b"SINGLE_REVERT_LOCAL_SECRET\n";
            repo.write_file("local.ign", single_secret);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open single abort repo");

            let err = crate::commands::repo_revert_abort_in_state(
                &app_state,
                RevertAbortRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r7-p001-single-abort-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Single-commit Revert Abort MUST block overwriting ignored local.ign");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("single details")["reason"],
                "revert_abort_would_overwrite_untracked_or_ignored"
            );
            assert_eq!(repo.read_file("local.ign"), single_secret);
            assert!(repo.path().join(".git").join("REVERT_HEAD").exists());
        }

        // === 子场景 C：恢复目标树包含文件 `sub`，磁盘存在嵌套 Git 仓库 `sub/.git` -> Abort 必须拒绝 ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p001-nested", true);
            repo.write_file("a.txt", b"a0\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("a.txt", b"a1\n");
            repo.write_file("sub", b"file-sub-in-c1\n");
            repo.git_ok(&["add", "a.txt", "sub"]);
            repo.git_ok(&["commit", "-m", "feat: c1 add file sub and edit a.txt"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a2\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2 edit a.txt"]);

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("run single revert for nested repo test");
            assert!(!rev_out.status.success(), "must pause on conflict");
            assert!(!repo.path().join("sub").exists());

            // 在 `sub` 位置初始化独立嵌套 Git 仓库
            let nested_dir = repo.path().join("sub");
            fs::create_dir_all(&nested_dir).expect("mkdir sub");
            let init_nested = build_isolated_test_git_cmd(
                &repo.env_state,
                &nested_dir,
                &["init", "--template="],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("init nested repo");
            assert!(init_nested.status.success());
            fs::write(nested_dir.join("inside.txt"), b"NESTED_REPO_SECRET\n")
                .expect("write inside.txt");

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open nested abort repo");

            let err = crate::commands::repo_revert_abort_in_state(
                &app_state,
                RevertAbortRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r7-p001-nested-abort-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Abort MUST block overwriting nested Git repository at target path");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("nested details")["reason"],
                "revert_abort_would_overwrite_untracked_or_ignored"
            );
            assert_eq!(
                fs::read(nested_dir.join("inside.txt")).expect("read inside.txt"),
                b"NESTED_REPO_SECRET\n"
            );
            assert!(repo.path().join(".git").join("REVERT_HEAD").exists());
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-02：Stash Save 写前必须识别 `assume-unchanged` / `skip-worktree` 隐藏的已跟踪工作区修改并拒绝，
/// 防止 Git 跳过捕获却经内部 Hard Reset 销毁独有修改；同时放行内容一致的 `assume-unchanged` 与磁盘未检出的 sparse `skip-worktree`。
#[test]
fn r7_p0_02_stash_save_blocks_hidden_assume_unchanged_and_skip_worktree_changes() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r7-p002-stash-d0");
        let repo = TempGitRepo::new("turret-m12-r7-p002-stash", true);
        repo.write_file("config.txt", b"A\n");
        repo.write_file("normal.txt", b"X\n");
        repo.write_file("sparse.txt", b"S\n");
        repo.git_ok(&["add", "config.txt", "normal.txt", "sparse.txt"]);
        repo.git_ok(&["commit", "-m", "feat: base files"]);

        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open stash hidden repo");

        // 1. 反向（报告核心复现场景）：`config.txt` 有独有内容 C 并设置 `assume-unchanged`，`normal.txt` 有普通修改 Y
        repo.write_file("config.txt", b"C-unique-hidden\n");
        repo.git_ok(&["update-index", "--assume-unchanged", "config.txt"]);
        repo.write_file("normal.txt", b"Y-normal\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");

        let err_au = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("should block hidden assume-unchanged".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r7-p002-stash-au-blocked".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect_err("Stash Save MUST reject hidden assume-unchanged worktree changes");
        assert_eq!(err_au.code, AppErrorCode::RepoConflict);
        let d_au = err_au.details.as_ref().expect("au details");
        assert_eq!(d_au["reason"], "stash_save_hidden_tracked_changes_blocked");
        assert!(
            d_au["hiddenPaths"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "config.txt")),
            "hiddenPaths MUST report config.txt: {d_au:?}"
        );
        // 独有修改 C 与普通修改 Y 均完整保留，且未生成任何 Stash
        assert_eq!(repo.read_file("config.txt"), b"C-unique-hidden\n");
        assert_eq!(repo.read_file("normal.txt"), b"Y-normal\n");
        let list_after_au = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes");
        assert!(list_after_au.stashes.is_empty());

        // 2. 反向：磁盘存在的 `skip-worktree` 隐藏修改同样必须拒绝
        repo.git_ok(&["update-index", "--no-assume-unchanged", "config.txt"]);
        repo.write_file("config.txt", b"A\n");
        repo.write_file("sparse.txt", b"S-hidden-skip-worktree\n");
        repo.git_ok(&["update-index", "--skip-worktree", "sparse.txt"]);
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");

        let err_sw = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("should block hidden skip-worktree".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r7-p002-stash-sw-blocked".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect_err("Stash Save MUST reject hidden skip-worktree worktree changes");
        assert_eq!(err_sw.code, AppErrorCode::RepoConflict);
        assert_eq!(
            err_sw.details.as_ref().expect("sw details")["reason"],
            "stash_save_hidden_tracked_changes_blocked"
        );
        assert_eq!(repo.read_file("sparse.txt"), b"S-hidden-skip-worktree\n");

        // 3. 正向：`assume-unchanged` 文件内容与 Index 一致且 `skip-worktree` 文件磁盘不存在（合法 sparse-checkout）-> 允许 Stash Save
        repo.git_ok(&["update-index", "--assume-unchanged", "config.txt"]);
        fs::remove_file(repo.path().join("sparse.txt")).expect("remove sparse file to emulate sparse-checkout");
        let snap3 = handle.refresh_snapshot(None).await.expect("refresh 3");

        let ok_save = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap3.repo_id.clone(),
                message: Some("clean assume-unchanged and sparse skip-worktree allowed".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r7-p002-stash-clean-ok".to_string(),
                expected_state_version: snap3.state_version,
                expected_index_version: snap3.index_version,
            },
        )
        .await
        .expect("Stash Save with unmodified assume-unchanged and sparse skip-worktree MUST succeed");
        assert!(ok_save.created_stash_oid.is_some());
        assert_eq!(repo.read_file("normal.txt"), b"X\n");

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-03：多步 Revert Continue 当中间步修改 `.gitattributes`（如从 `merge=text` 恢复 `merge=union`）且仍有后续步骤时，
/// 必须保守 fail-closed 拒绝 Continue（防止预演误判冲突提前 break 导致后续步覆盖本地 ignored `secret.ign`）；
/// 当修改 `.gitattributes` 的提交为最后一步（无后续步骤）时正常放行。
#[test]
fn r7_p0_03_revert_continue_blocks_gitattributes_change_with_subsequent_steps() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r7-p003-d0");

        // === 子场景 A：严格复现报告 C0..C5 历史结构 + 本地 ignored `secret.ign` ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p003-attr", true);
            repo.write_file(".gitignore", b"secret.ign\n");
            repo.write_file(".gitattributes", b"b merge=union\n");
            repo.write_file("a", b"a0\n");
            repo.write_file("b", b"b0\n");
            repo.write_file("secret.ign", b"tracked-secret-from-c0\n");
            repo.git_ok(&["add", ".gitignore", ".gitattributes", "a", "b"]);
            repo.git_ok(&["add", "-f", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base union and secret.ign"]);

            repo.write_file("a", b"a1\n");
            repo.git_ok(&["add", "a"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file(".gitattributes", b"b merge=text\n");
            repo.git_ok(&["add", ".gitattributes"]);
            repo.git_ok(&["commit", "-m", "feat: c2 switch b to merge=text"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("b", b"b1\n");
            repo.git_ok(&["add", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit b"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["rm", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c4 delete secret.ign"]);
            let c4_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a", b"a5\n");
            repo.write_file("b", b"b5\n");
            repo.git_ok(&["add", "a", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c5 edit a and b"]);
            let c5_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            // 工作区重新生成本地 ignored `secret.ign`
            let local_secret = b"LOCAL_IGNORED_SECRET_MUST_SURVIVE\n";
            repo.write_file("secret.ign", local_secret);

            // 启动多提交 Revert：按 C1 C2 C3 C4 顺序执行，C1 在 `a` 冲突暂停
            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid, &c3_oid, &c4_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("run multi revert c1..c4");
            assert!(!rev_out.status.success(), "must pause on C1 conflict");
            repo.write_file("a", b"a-resolved\n");
            repo.git_ok(&["add", "a"]);

            let idx_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
            let todo_before =
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo");

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open attr continue repo");

            let cont_err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r7-p003-attr-continue-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST fail-closed when intermediate step modifies .gitattributes");
            assert_eq!(cont_err.code, AppErrorCode::RepoConflict);
            let details = cont_err.details.as_ref().expect("cont details");
            assert_eq!(
                details["reason"],
                "revert_continue_subsequent_steps_unverifiable"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c5_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx after"),
                idx_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("todo"))
                    .expect("todo after"),
                todo_before
            );
            assert_eq!(repo.read_file("secret.ign"), local_secret);
        }

        // === 子场景 B（正向对照）：修改 `.gitattributes` 的提交是最后一步（无后续步骤）-> 允许正常 Continue ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p003-attr-last", true);
            repo.write_file(".gitattributes", b"b merge=union\n");
            repo.write_file("a", b"a0\n");
            repo.git_ok(&["add", ".gitattributes", "a"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("a", b"a1\n");
            repo.git_ok(&["add", "a"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file(".gitattributes", b"b merge=text\n");
            repo.git_ok(&["add", ".gitattributes"]);
            repo.git_ok(&["commit", "-m", "feat: c2 edit .gitattributes"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a", b"a3\n");
            repo.git_ok(&["add", "a"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit a again"]);

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("run multi revert c1 c2");
            assert!(!rev_out.status.success(), "must pause on C1");
            repo.write_file("a", b"a-resolved-last\n");
            repo.git_ok(&["add", "a"]);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open last attr repo");

            let ok_resp = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r7-p003-attr-last-ok".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect("Revert Continue with .gitattributes change on final step MUST succeed");
            assert!(!ok_resp.has_conflicts);
            assert_eq!(ok_resp.snapshot.operation_kind, RepoOperationKind::None);
            assert_eq!(repo.read_file(".gitattributes"), b"b merge=union\n");
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-04 & W3A-R5-P1-02：Hard Reset 统一通过 Git 原生 `hash-object --path` 判定转换后内容匹配 Index：
/// - 放行合法具名过滤器 `*.txt -text filter=set`（不再因 `check-attr` 文本歧义 `"set"` 误拒）；
/// - 拦截 `*.txt text=auto` 下含独立 CR 字节（Index=`a\rb\n`、工作区=`a\rb\r\n`、`assume-unchanged`）的真实内容修改；
/// - 放行 `*.txt text=auto` 下纯文本文件的正常 CRLF 换行差异（Index=`hello\n`、工作区=`hello\r\n`）。
#[test]
fn r7_p0_04_and_p1_02_hard_reset_unifies_git_clean_verification_for_text_auto_and_filter_set() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r7-p004-d0");

        // === 子场景 A（W3A-R5-P1-02）：合法具名过滤器 `filter=set` 干净工作区放行 ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p102-filter-set", true);
            let bin_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p102-bin");
            let is_windows = platform::current_platform() == PlatformTarget::Windows;
            let filter_bin = bin_dir
                .path()
                .join(if is_windows { "dos-filter-r7.exe" } else { "dos-filter-r7" });
            fs::write(&filter_bin, build_r7_dos_filter_binary_bytes()).expect("write dos filter");
            platform::set_executable_permissions(&filter_bin).expect("chmod dos filter");
            let bin_str = filter_bin.to_string_lossy().replace('\\', "/");

            repo.git_ok(&[
                "config",
                "--local",
                "filter.set.clean",
                &format!("\"{bin_str}\" --clean"),
            ]);
            repo.git_ok(&[
                "config",
                "--local",
                "filter.set.smudge",
                &format!("\"{bin_str}\" --smudge"),
            ]);
            repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);

            repo.write_file(".gitattributes", b"*.txt -text filter=set\n");
            repo.write_file("notes.txt", b"a\r\n");
            repo.write_file("other.md", b"v1\n");
            repo.git_ok(&["add", ".gitattributes", "notes.txt", "other.md"]);
            repo.git_ok(&["commit", "-m", "feat: c1 filter=set"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            assert_eq!(repo.git_stdout(&["show", ":notes.txt"]), "a\n");
            assert_eq!(repo.read_file("notes.txt"), b"a\r\n");
            assert!(repo.git_stdout(&["status", "--porcelain"]).trim().is_empty());

            repo.write_file("other.md", b"v2\n");
            repo.git_ok(&["add", "other.md"]);
            repo.git_ok(&["commit", "-m", "feat: c2 update other.md"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open filter=set repo");

            let resp = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Hard,
                    expected_head_oid: c2_oid,
                    operation_id: "op-r7-p102-filter-set-ok".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
            )
            .await
            .expect("Hard Reset on clean -text filter=set working tree MUST succeed");
            assert_eq!(resp.new_head_oid, c1_oid);
            assert_eq!(repo.read_file("other.md"), b"v1\n");
            assert_eq!(repo.read_file("notes.txt"), b"a\r\n");
        }

        // === 子场景 B（W3A-R6-P0-04）：`cr.txt text=auto` + 独立 CR 字节（`a\rb\n` -> `a\rb\r\n`）必须拦截，纯文本 `text=auto eol=crlf` 正常放行 ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p004-text-auto-cr", true);
            repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
            repo.write_file(
                ".gitattributes",
                b"cr.txt text=auto\nplain.txt text=auto eol=crlf\n",
            );
            repo.write_file("cr.txt", b"a\rb\n");
            repo.write_file("plain.txt", b"hello\r\n");
            repo.write_file("other.md", b"v1\n");
            repo.git_ok(&["add", ".gitattributes", "cr.txt", "plain.txt", "other.md"]);
            repo.git_ok(&["commit", "-m", "feat: c1 base text=auto"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            // 实证：plain.txt 在 Index 中为 LF（`hello\n`），磁盘为 CRLF（`hello\r\n`），且 Git 认定干净
            assert_eq!(repo.git_stdout(&["show", ":plain.txt"]), "hello\n");
            assert_eq!(repo.read_file("plain.txt"), b"hello\r\n");
            assert!(repo.git_stdout(&["status", "--porcelain"]).trim().is_empty());

            repo.write_file("other.md", b"v2\n");
            repo.git_ok(&["add", "other.md"]);
            repo.git_ok(&["commit", "-m", "feat: c2 update other.md"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            // 构造报告精确反例：工作区将 `cr.txt` 改为 `a\rb\r\n` 并设置 `assume-unchanged` 隐藏状态
            repo.write_file("cr.txt", b"a\rb\r\n");
            repo.git_ok(&["update-index", "--assume-unchanged", "cr.txt"]);
            assert!(
                repo.git_stdout(&["status", "--porcelain"]).trim().is_empty(),
                "assume-unchanged cr.txt should appear clean to git status"
            );

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap_blocked) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open text=auto cr repo");

            let err_cr = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap_blocked.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Hard,
                    expected_head_oid: c2_oid.clone(),
                    operation_id: "op-r7-p004-text-auto-cr-blocked".to_string(),
                    expected_state_version: snap_blocked.state_version,
                    expected_index_version: snap_blocked.index_version,
                },
            )
            .await
            .expect_err("Hard Reset MUST reject standalone-CR CRLF change under text=auto");
            assert_eq!(err_cr.code, AppErrorCode::StaleState);
            assert_eq!(
                err_cr.details.as_ref().expect("cr details")["reason"],
                "hard_reset_crlf_change_without_text_attr"
            );
            assert_eq!(repo.read_file("cr.txt"), b"a\rb\r\n");
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

            // 正向对照：恢复 `cr.txt` 为 `a\rb\n`，保留 `plain.txt` 为磁盘 CRLF / Index LF -> Git `hash-object --path` 转换为 `hello\n`，必须放行
            repo.git_ok(&["update-index", "--no-assume-unchanged", "cr.txt"]);
            repo.write_file("cr.txt", b"a\rb\n");
            assert_eq!(repo.read_file("plain.txt"), b"hello\r\n");
            assert!(
                repo.git_stdout(&["status", "--porcelain"]).trim().is_empty(),
                "plain.txt with CRLF under text=auto eol=crlf MUST be clean"
            );
            let snap_ok = handle.refresh_snapshot(None).await.expect("refresh ok");
            let resp_ok = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap_ok.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Hard,
                    expected_head_oid: c2_oid,
                    operation_id: "op-r7-p004-text-auto-plain-ok".to_string(),
                    expected_state_version: snap_ok.state_version,
                    expected_index_version: snap_ok.index_version,
                },
            )
            .await
            .expect("Hard Reset on clean text=auto plain.txt with CRLF MUST succeed");
            assert_eq!(resp_ok.new_head_oid, c1_oid);
            assert_eq!(repo.read_file("other.md"), b"v1\n");
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P1-01：合法 `-m 1` 混合提交序列（合并提交 + 普通单父提交）在第一步冲突解决后 Continue 必须正常放行；
/// 同时对越界 `mainline`（如 `mainline=2` 对应单父提交）仍保持严格拒绝。
#[test]
fn r7_p1_01_revert_continue_allows_mainline_1_for_single_parent_and_rejects_out_of_range() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r7-p101-d0");
        let repo = TempGitRepo::new("turret-m12-r7-p101-mainline", true);
        repo.write_file("a.txt", b"a0\n");
        repo.write_file("b.txt", b"b0\n");
        repo.git_ok(&["add", "a.txt", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c0 base"]);

        repo.git_ok(&["checkout", "-b", "side"]);
        repo.write_file("side.txt", b"side1\n");
        repo.git_ok(&["add", "side.txt"]);
        repo.git_ok(&["commit", "-m", "feat: side1"]);

        repo.git_ok(&["checkout", "main"]);
        repo.write_file("a.txt", b"a1\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: main1"]);

        repo.git_ok(&["merge", "--no-ff", "-m", "merge: side into main", "side"]);
        let merge_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("b.txt", b"b1\n");
        repo.git_ok(&["add", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: single-parent commit"]);
        let single_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 在 HEAD 修改 side.txt 使撤销 merge_oid 时第一步冲突暂停
        repo.write_file("side.txt", b"side-conflict-on-head\n");
        repo.git_ok(&["add", "side.txt"]);
        repo.git_ok(&["commit", "-m", "feat: edit side.txt to trigger conflict"]);

        let rev_out = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["revert", "--no-edit", "-m", "1", &merge_oid, &single_oid],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("run mixed mainline revert");
        assert!(
            !rev_out.status.success(),
            "first merge commit revert must pause on side.txt conflict"
        );
        repo.git_ok(&["rm", "-f", "side.txt"]);

        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open mainline mixed repo");

        // 1. 反向验证：先将 `sequencer/opts` 临时改为 `mainline = 2`（超出单父提交 `single_oid` 的 1 个父提交）-> 必须拒绝
        let opts_path = repo.path().join(".git").join("sequencer").join("opts");
        let orig_opts = fs::read(&opts_path).expect("read sequencer/opts");
        let orig_opts_str = String::from_utf8_lossy(&orig_opts).into_owned();
        let bad_opts_str = orig_opts_str.replace("mainline = 1", "mainline = 2");
        assert_ne!(bad_opts_str, orig_opts_str, "opts must contain mainline = 1");
        fs::write(&opts_path, bad_opts_str.as_bytes()).expect("write mainline=2 opts");

        let err_m2 = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap.repo_id.clone(),
                operation_id: "op-r7-p101-mainline-2-blocked".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: Some(snap.index_version),
            },
        )
        .await
        .expect_err("mainline=2 on subsequent single-parent commit MUST be rejected");
        assert_eq!(err_m2.code, AppErrorCode::RepoConflict);
        assert_eq!(
            err_m2.details.as_ref().expect("m2 details")["reason"],
            "revert_continue_subsequent_steps_unverifiable"
        );

        // 2. 正向验证：恢复 `mainline = 1` 后 Continue 必须成功执行完合并提交 + 单父提交整个序列
        fs::write(&opts_path, &orig_opts).expect("restore mainline=1 opts");
        let snap_ok = handle.refresh_snapshot(None).await.expect("refresh ok");
        let ok_resp = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap_ok.repo_id.clone(),
                operation_id: "op-r7-p101-mainline-1-ok".to_string(),
                expected_state_version: snap_ok.state_version,
                expected_index_version: Some(snap_ok.index_version),
            },
        )
        .await
        .expect("Continue with mainline=1 on merge + single-parent sequence MUST succeed");
        assert!(!ok_resp.has_conflicts);
        assert_eq!(ok_resp.snapshot.operation_kind, RepoOperationKind::None);
        assert_eq!(repo.read_file("b.txt"), b"b0\n");

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P1-02：`RepoManager::resolve_bookmark_data_dir` 在未配置 `data_dir` 且走回退分支调用 `self.data_dir()` 时
/// 必须在独立语句中先释放 `self.data_dir` 互斥锁，绝不在 Rust 2021 `if let` 作用域下发生同线程自锁（纯内存验证，零真实磁盘读写）。
#[test]
fn r7_p1_02_resolve_bookmark_data_dir_fallback_does_not_self_deadlock() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let manager = crate::repo_manager::RepoManager::new(EnvFixState::new());
        assert!(!manager.has_configured_data_dir());
        let resolved = manager
            .resolve_bookmark_data_dir_for_test()
            .expect("resolve_bookmark_data_dir fallback MUST NOT deadlock");
        let direct = manager.data_dir();
        let _ = tx.send((resolved, direct));
    });
    let (resolved, direct) = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("resolve_bookmark_data_dir timed out — mutex self-deadlock regression!");
    assert_eq!(resolved, direct);
}

/// W3A-R6-P1-03：安全强推禁止含嵌入式明文凭据或 HTTP(S) 用户信息的推送地址进入命令参数与 `GIT_TRACE2_EVENT` 日志，
/// 且脱敏错误绝不回显明文密码，同时保留常规无凭据推送与系统凭据管理器路径。
#[test]
fn r7_p1_03_force_push_rejects_embedded_credentials_and_preserves_normal_push() {
    // 1. 纯函数与参数构造层断言
    for secret_url in [
        "https://alice:TOP_SECRET_PWD@example.com/team/repo.git",
        "http://alice:TOP_SECRET_PWD@example.com/team/repo.git",
        "https://ghp_secretToken12345@github.com/org/repo.git",
        "https://alice@example.com/team/repo.git",
        "ssh://alice:TOP_SECRET_PWD@example.com/team/repo.git",
        "helper::https://alice:TOP_SECRET_PWD@example.com/team/repo.git",
    ] {
        assert!(
            push_url_contains_embedded_credentials(secret_url),
            "MUST detect embedded credentials in '{secret_url}'"
        );
        let err = build_safe_force_push_with_lease_git_args(
            "origin",
            secret_url,
            "main",
            &"a".repeat(40),
            "refs/heads/main",
            &"b".repeat(40),
        )
        .expect_err("build_safe_force_push_with_lease_git_args MUST reject embedded credentials");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        let serialized = serde_json::to_string(&err).expect("serialize err");
        assert!(
            !serialized.contains("TOP_SECRET_PWD") && !serialized.contains("ghp_secretToken12345"),
            "error MUST NOT echo plaintext credentials: {serialized}"
        );
    }

    for clean_url in [
        "https://example.com/team/repo.git",
        "https://example.com/@scope/repo.git",
        "ssh://git@github.com/org/repo.git",
        "git@github.com:org/repo.git",
        "file:///tmp/user@host/bare.git",
    ] {
        assert!(
            !push_url_contains_embedded_credentials(clean_url),
            "MUST allow clean URL '{clean_url}'"
        );
        assert!(
            build_safe_force_push_with_lease_git_args(
                "origin",
                clean_url,
                "main",
                &"a".repeat(40),
                "refs/heads/main",
                &"b".repeat(40),
            )
            .is_ok(),
            "clean URL '{clean_url}' MUST build force-push args cleanly"
        );
    }

    // 2. 真实端到端：带嵌入式明文密码的 HTTPS 远端在发起强推前即被拒绝且零凭据泄露
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r7-p103-d0");
        let fx = DualCloneBareFixture::new("turret-m12-r7-p103-fpush");
        let orig_bare_url = fx.origin_push_url(&fx.clone_a);
        let base_oid = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);

        let secret_url = "https://alice:SUPER_SECRET_R7_TOKEN@example.invalid/team/repo.git";
        fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", secret_url]);

        let app_state = d0.create_app_state(fx.isolated_git_envs());
        let (handle, snap) = app_state
            .repo_manager
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open clone_a");

        let err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: secret_url.to_string(),
                local_branch: "main".to_string(),
                expected_local_oid: base_oid.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: base_oid.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r7-p103-secret-url-blocked".to_string(),
                expected_state_version: snap.state_version,
            },
            |_frame| {},
        )
        .await
        .expect_err("Force-push with embedded HTTPS credentials MUST be rejected before Trace2");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        let serialized = serde_json::to_string(&err).expect("serialize err");
        assert!(
            !serialized.contains("SUPER_SECRET_R7_TOKEN"),
            "rejected error MUST NOT leak plaintext credential: {serialized}"
        );

        // 恢复正常无凭据本地 bare 远端并改写本地提交，验证正常强推路径完全不受影响
        fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", &orig_bare_url]);
        fs::write(fx.clone_a.join("app.txt"), b"v2-amended\n").expect("write amended");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: amended X"]);
        let new_local_oid = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        let snap_ok = handle.refresh_snapshot(None).await.expect("refresh ok");

        let ok_resp = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_ok.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: orig_bare_url,
                local_branch: "main".to_string(),
                expected_local_oid: new_local_oid.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: base_oid,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r7-p103-clean-push-ok".to_string(),
                expected_state_version: snap_ok.state_version,
            },
            |_frame| {},
        )
        .await
        .expect("Force-push to clean remote URL MUST succeed");
        assert!(!ok_resp.rejected_non_fast_forward);
        assert_eq!(
            fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            new_local_oid
        );

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P1-05：`keepIndex=true` 在空 Index 树（如已暂存删除全部已跟踪文件）下写前必须拒绝，
/// 保持原暂存删除状态与工作区原样；非空 Index 下正常成功且写后核验 Index 树与写前预期一致（篡改时输出明确告警）。
#[test]
fn r7_p1_05_stash_save_keep_index_rejects_empty_index_tree_and_verifies_post_index() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r7-p105-d0");

        // === 子场景 A：仅存在唯一已跟踪文件 `only.txt`，暂存删除后 Index 成为空树 ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p105-empty-idx", false);
            repo.write_file("only.txt", b"only tracked file\n");
            repo.git_ok(&["add", "only.txt"]);
            repo.git_ok(&["commit", "-m", "feat: single tracked file"]);
            repo.git_ok(&["rm", "only.txt"]);
            assert_eq!(
                repo.git_stdout(&["write-tree"]).trim(),
                crate::git::reader::EMPTY_TREE_OID
            );

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open empty-index repo");

            let err = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap.repo_id.clone(),
                    message: Some("keep-index on empty index tree".to_string()),
                    include_untracked: false,
                    keep_index: true,
                    operation_id: "op-r7-p105-empty-idx-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
            )
            .await
            .expect_err("Stash Save with keepIndex=true on empty index tree MUST be rejected");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("empty idx details")["reason"],
                "stash_save_keep_index_empty_index_unsupported"
            );
            // 暂存删除与空 Index 树必须毫发无损，且未生成 Stash
            assert!(!repo.path().join("only.txt").exists());
            assert_eq!(
                repo.git_stdout(&["write-tree"]).trim(),
                crate::git::reader::EMPTY_TREE_OID
            );
            let list = crate::commands::repo_list_stashes_in_state(
                &app_state,
                StashListRequest {
                    repo_id: snap.repo_id.clone(),
                },
            )
            .await
            .expect("list stashes");
            assert!(list.stashes.is_empty());

            // 对照：`keepIndex=false` 在同一场景下应正常创建 Stash
            let snap_no_keep = handle.refresh_snapshot(None).await.expect("refresh no keep");
            let ok_no_keep = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap_no_keep.repo_id.clone(),
                    message: Some("default stash on empty index".to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: "op-r7-p105-empty-idx-no-keep-ok".to_string(),
                    expected_state_version: snap_no_keep.state_version,
                    expected_index_version: snap_no_keep.index_version,
                },
            )
            .await
            .expect("Stash Save with keepIndex=false MUST succeed");
            assert!(ok_no_keep.created_stash_oid.is_some());
            assert_eq!(repo.read_file("only.txt"), b"only tracked file\n");
        }

        // === 子场景 B：非空 Index + `keepIndex=true` 写后 Index 树一致性核验（正常无告警，写后篡改必报明确告警） ===
        {
            let repo = TempGitRepo::new("turret-m12-r7-p105-post-verify", true);
            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, _) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open post-verify repo");
            let token = handle.session_token();

            repo.write_file("README.md", b"# staged keep-index\n");
            repo.git_ok(&["add", "README.md"]);
            repo.write_file("tracked.txt", b"unstaged body\n");
            let snap_ok = handle.refresh_snapshot(None).await.expect("refresh ok");
            let resp_ok = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap_ok.repo_id.clone(),
                    message: Some("valid keep-index".to_string()),
                    include_untracked: false,
                    keep_index: true,
                    operation_id: "op-r7-p105-nonempty-ok".to_string(),
                    expected_state_version: snap_ok.state_version,
                    expected_index_version: snap_ok.index_version,
                },
            )
            .await
            .expect("non-empty keepIndex=true MUST succeed");
            assert!(resp_ok.created_stash_oid.is_some());
            assert!(
                resp_ok.diagnostic_output.is_none(),
                "clean keepIndex=true should not emit mismatch warning: {:?}",
                resp_ok.diagnostic_output
            );
            assert_eq!(repo.read_file("README.md"), b"# staged keep-index\n");

            // 模拟写后 Index 意外丢失暂存改动 -> 写后核验必须产出明确诊断警告而非静默放过
            repo.write_file("tracked.txt", b"unstaged body 2\n");
            let snap_tamper = handle.refresh_snapshot(None).await.expect("refresh tamper");
            let rp = repo.path().to_path_buf();
            let env_state_clone = repo.env_state.clone();
            let envs_clone = repo.isolated_git_envs();
            let resp_tamper = stash_save_with_hooks(
                &handle,
                &token,
                StashSaveRequest {
                    repo_id: snap_tamper.repo_id.clone(),
                    message: Some("keep-index post drift".to_string()),
                    include_untracked: false,
                    keep_index: true,
                    operation_id: "op-r7-p105-post-drift-warn".to_string(),
                    expected_state_version: snap_tamper.state_version,
                    expected_index_version: snap_tamper.index_version,
                },
                None,
                StashSaveTestHooks {
                    after_push: Some(Box::new(move || {
                        let out = build_isolated_test_git_cmd(
                            &env_state_clone,
                            &rp,
                            &["reset", "--mixed", "HEAD"],
                            &envs_clone,
                        )
                        .output()
                        .expect("simulate post-push index loss");
                        assert!(out.status.success());
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect("post-push drift should preserve created stash outcome with diagnostic");
            assert!(resp_tamper.created_stash_oid.is_some());
            let diag = resp_tamper
                .diagnostic_output
                .as_deref()
                .expect("post-push index mismatch MUST emit diagnostic warning");
            assert!(
                diag.contains("keepIndex=true") && diag.contains("不一致"),
                "diagnostic MUST report keepIndex post-index mismatch: {diag}"
            );
        }

        d0.assert_decoy_untouched();
    });
}
