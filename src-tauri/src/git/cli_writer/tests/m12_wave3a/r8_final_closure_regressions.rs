//! M1.2 Wave 3A 第 8/9 轮最终收口精准回归测试（清零第 7/8 轮独立复审全部阻断缺陷）：
//! - W3A-R6-P0-01：Revert Abort、首次 Revert 与多提交 Revert Continue 共享 gitlink / 嵌套仓库边界保护（覆盖目标、祖先与后代关系，阻止 `vendor/sub` gitlink 被普通文件 `vendor` 递归删除）；
//! - W3A-R6-P0-03：多步 Revert Continue 监控 `core.attributesFile`（含带首尾空白原始路径）与 Git 实际生效的共享 `info/attributes`（含 `info` 目录符号链接、目标文件暂不存在与 linked worktree 共享路径）时统一逐分量追踪全部链接分量与解析终点，遇循环/不可解析上下文一律 fail-closed 拒绝；
//! - W3A-R8-P1-01：将文件链接、目录链接、循环链接与静态外部配置对照拆分为独立测试，严格断言链接创建成功并禁止静默跳过；
//! - W3A-R6-P1-03：双端强推凭据保护覆盖 URL 查询串敏感字段、域账号与带密码 SCP 边界，实证断言 Trace2 临时文件在拦截路径零创建、在正常路径零明文凭据；
//! - W3A-R7-P0-01：Stash Save（含默认与 `keepIndex=true`）启动前核查 HEAD 恢复树与需保留 Index 树的 gitlink / 嵌套仓库类型转换，阻止内部 Hard Reset 递归销毁嵌套仓库；
//! - W3A-R7-P0-02：稀疏检出（`SKIP_WORKTREE`）下 `stash pop --index` 写后核验工作区独有修改恢复完整性，未完整恢复时禁止自动 Drop 并保留原 Stash；
//! - W3A-R7-P1-01：Revert Abort 写前校验 `sequencer/abort-safety` 与当前 HEAD 语义一致，写后对照恢复目标与权威 HEAD，绝不把未回退结果按成功交付；
//! - W3A-R7-P1-02：`sequencer/todo` 按原始字节解析动作与提交标识符，兼容 `i18n.logOutputEncoding=ISO-8859-1` 生成的合法非 UTF-8 提交主题，并在实仓拒绝非法非 `revert` 指令；
//! - W3A-R7-P1-03：Stash Save 在有效 `core.fileMode=true` 下将所有者可执行位纳入 `assume-unchanged` 隐藏修改检测及写前/写后工作树内容证据。

use super::*;
use crate::git::cli_writer::history_revert_continue_guard::parse_sequencer_todo_revert_specs;
use crate::git::cli_writer::stash_save::{stash_save_with_hooks, StashSaveTestHooks};
use crate::git::cli_writer::sync_force_push::{
    build_safe_force_push_with_lease_git_args, force_push_with_lease_with_hooks, ForcePushTestHooks,
};
use crate::ipc::{
    ForcePushWithLeaseRequest, RevertAbortRequest, RevertCommitRequest, RevertContinueRequest,
    StashDropStatus, StashListRequest, StashPopRequest, StashSaveRequest, SyncAuthMode,
};
use crate::ipc_m12::push_url_contains_embedded_credentials;

/// 在指定路径初始化一个包含本机提交、未提交修改及被忽略文件的独立嵌套 Git 仓库
fn create_nested_repo_with_local_data(
    env_state: &EnvFixState,
    nested_dir: &Path,
    isolated_envs: &[(OsString, OsString)],
) {
    fs::create_dir_all(nested_dir).expect("create nested repo dir");
    let run_in_nested = |args: &[&str]| {
        let out = build_isolated_test_git_cmd(env_state, nested_dir, args, isolated_envs)
            .output()
            .unwrap_or_else(|err| panic!("nested git {:?} failed: {err}", args));
        assert!(
            out.status.success(),
            "nested git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_in_nested(&["init", "--template="]);
    run_in_nested(&["config", "user.name", "Nested Tester"]);
    run_in_nested(&["config", "user.email", "nested@example.test"]);
    fs::write(nested_dir.join(".gitignore"), b"local.ign\n").expect("write nested .gitignore");
    fs::write(nested_dir.join("lib.txt"), b"nested-committed-v1\n").expect("write lib.txt");
    run_in_nested(&["add", ".gitignore", "lib.txt"]);
    run_in_nested(&["commit", "-m", "feat: nested local-only commit"]);
    fs::write(nested_dir.join("uncommitted.txt"), b"NESTED_UNCOMMITTED_DATA\n")
        .expect("write uncommitted");
    fs::write(nested_dir.join("local.ign"), b"NESTED_IGNORED_SECRET\n").expect("write local.ign");
}

/// 校验嵌套仓库的 `.git`、本机提交、未提交修改及被忽略文件均完好无损
fn assert_nested_repo_intact(nested_dir: &Path) {
    assert!(
        nested_dir.join(".git").exists(),
        "nested repo .git MUST survive: {}",
        nested_dir.display()
    );
    assert_eq!(
        fs::read(nested_dir.join("lib.txt")).expect("read nested lib.txt"),
        b"nested-committed-v1\n"
    );
    assert_eq!(
        fs::read(nested_dir.join("uncommitted.txt")).expect("read nested uncommitted.txt"),
        b"NESTED_UNCOMMITTED_DATA\n"
    );
    assert_eq!(
        fs::read(nested_dir.join("local.ign")).expect("read nested local.ign"),
        b"NESTED_IGNORED_SECRET\n"
    );
}

/// W3A-R6-P0-01：Revert Abort、首次 Revert 与多提交 Revert Continue 均必须检查现有 gitlink 的祖先将被普通文件替换的场景
/// （例如恢复目标包含普通文件 `vendor`，而当前 Index 已暂存后代 gitlink `vendor/sub`），阻止 Git 递归移除嵌套仓库。
#[test]
fn r8_p0_01_revert_abort_first_and_continue_block_ancestor_file_over_nested_gitlink() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r6p001-d0");

        // === 子场景 A：Revert Abort — 恢复目标含普通文件 `vendor`，冲突期间删除 `vendor` 并暂存后代 gitlink `vendor/sub` ===
        {
            let repo = TempGitRepo::new("turret-m12-r8-r6p001-abort", true);
            repo.write_file("a.txt", b"a0\n");
            repo.write_file("vendor", b"regular-file-vendor-c0\n");
            repo.git_ok(&["add", "a.txt", "vendor"]);
            repo.git_ok(&["commit", "-m", "feat: c0 add regular file vendor"]);

            repo.write_file("a.txt", b"a1\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a2\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2 edit a again"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            // 触发单提交 Revert 冲突暂停（恢复目标 HEAD = c2，含普通文件 `vendor`）
            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start conflicting revert");
            assert!(!rev_out.status.success(), "revert must pause on conflict");

            // 冲突处理期间删除普通文件 `vendor`，在 `vendor/sub` 放入独立嵌套 Git 仓库并暂存为 `160000` gitlink
            repo.git_ok(&["rm", "-f", "vendor"]);
            let nested_sub = repo.path().join("vendor").join("sub");
            create_nested_repo_with_local_data(&repo.env_state, &nested_sub, &repo.isolated_git_envs());
            repo.git_ok(&["add", "vendor/sub"]);
            assert!(
                repo.git_stdout(&["ls-files", "--stage", "vendor/sub"])
                    .starts_with("160000 "),
                "vendor/sub MUST be staged as 160000 gitlink"
            );

            let idx_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
            let rev_head_before =
                fs::read(repo.path().join(".git").join("REVERT_HEAD")).expect("REVERT_HEAD");

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open abort nested gitlink repo");

            let abort_err = crate::commands::repo_revert_abort_in_state(
                &app_state,
                RevertAbortRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r8-r6p001-abort-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Abort MUST block overwriting ancestor of staged gitlink vendor/sub");
            assert_eq!(abort_err.code, AppErrorCode::RepoConflict);
            let details = abort_err.details.as_ref().expect("abort details");
            assert_eq!(
                details["reason"],
                "revert_abort_would_overwrite_untracked_or_ignored"
            );
            assert!(
                details["conflictingPaths"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v == "vendor/sub")),
                "conflictingPaths MUST report vendor/sub: {details:?}"
            );
            assert_nested_repo_intact(&nested_sub);
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx after"),
                idx_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("REVERT_HEAD")).expect("REVERT_HEAD after"),
                rev_head_before
            );

            // 正向对照：移走 `vendor/sub` 并取消暂存该 gitlink 后，Abort 正常完成并恢复普通文件 `vendor`
            repo.git_ok(&["rm", "--cached", "-f", "vendor/sub"]);
            fs::remove_dir_all(repo.path().join("vendor")).expect("rm vendor dir");
            let snap_ok = handle.refresh_snapshot(None).await.expect("refresh ok");
            let ok_resp = crate::commands::repo_revert_abort_in_state(
                &app_state,
                RevertAbortRequest {
                    repo_id: snap_ok.repo_id.clone(),
                    operation_id: "op-r8-r6p001-abort-ok".to_string(),
                    expected_state_version: snap_ok.state_version,
                    expected_index_version: Some(snap_ok.index_version),
                },
            )
            .await
            .expect("Revert Abort after removing vendor/sub gitlink MUST succeed");
            assert!(!ok_resp.has_conflicts);
            assert_eq!(ok_resp.snapshot.operation_kind, RepoOperationKind::None);
            assert_eq!(repo.read_file("vendor"), b"regular-file-vendor-c0\n");
        }

        // === 子场景 B：首次 Revert — 同一提交将普通文件 `vendor` 替换为后代 gitlink `vendor/sub`，撤销该提交将直接触发无冲突 `remove_subtree` 递归销毁 ===
        {
            let repo = TempGitRepo::new("turret-m12-r8-r6p001-first", true);
            repo.write_file("vendor", b"regular-file-vendor-c0\n");
            repo.git_ok(&["add", "vendor"]);
            repo.git_ok(&["commit", "-m", "feat: c0 add file vendor"]);

            repo.git_ok(&["rm", "vendor"]);
            let nested_sub = repo.path().join("vendor").join("sub");
            create_nested_repo_with_local_data(&repo.env_state, &nested_sub, &repo.isolated_git_envs());
            repo.git_ok(&["add", "vendor/sub"]);
            repo.git_ok(&["commit", "-m", "feat: c1 replace file vendor with gitlink vendor/sub"]);
            let c1_replace_vendor = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open first revert nested gitlink repo");

            let first_err = crate::commands::repo_revert_commit_in_state(
                &app_state,
                RevertCommitRequest {
                    repo_id: snap.repo_id.clone(),
                    target_commit_oid: c1_replace_vendor.clone(),
                    expected_head_oid: c1_replace_vendor.clone(),
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-r8-r6p001-first-blocked".to_string(),
                    expected_state_version: snap.state_version,
                },
            )
            .await
            .expect_err("First Revert MUST block restoring regular file vendor over gitlink vendor/sub");
            assert_eq!(first_err.code, AppErrorCode::RepoConflict);
            let details = first_err.details.as_ref().expect("first details");
            assert_eq!(details["reason"], "revert_gitlink_or_nested_repo_blocked");
            assert_nested_repo_intact(&nested_sub);
            assert_eq!(
                repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
                c1_replace_vendor
            );
        }

        // === 子场景 C：多提交 Revert Continue — 第 1 步冲突解决后，第 2 步撤销将普通文件 `vendor` 替换为 `vendor/sub` gitlink 的提交 ===
        {
            let repo = TempGitRepo::new("turret-m12-r8-r6p001-cont", true);
            repo.write_file("a.txt", b"a0\n");
            repo.write_file("vendor", b"regular-file-vendor-c0\n");
            repo.git_ok(&["add", "a.txt", "vendor"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("a.txt", b"a1\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["rm", "vendor"]);
            let nested_sub = repo.path().join("vendor").join("sub");
            create_nested_repo_with_local_data(&repo.env_state, &nested_sub, &repo.isolated_git_envs());
            repo.git_ok(&["add", "vendor/sub"]);
            repo.git_ok(&["commit", "-m", "feat: c2 replace vendor with gitlink vendor/sub"]);
            let c2_replace_vendor = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a3\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit a conflict"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_replace_vendor],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start multi revert");
            assert!(!rev_out.status.success(), "must pause on c1 conflict");
            repo.write_file("a.txt", b"a-resolved\n");
            repo.git_ok(&["add", "a.txt"]);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open continue nested gitlink repo");

            let cont_err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r8-r6p001-cont-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST block subsequent step restoring file vendor over gitlink vendor/sub");
            assert_eq!(cont_err.code, AppErrorCode::RepoConflict);
            let details = cont_err.details.as_ref().expect("cont details");
            assert_eq!(
                details["reason"],
                "revert_continue_gitlink_or_nested_repo_blocked"
            );
            assert_nested_repo_intact(&nested_sub);
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R7-P0-01：Stash Save（含默认与 `keepIndex=true`）启动前必须核查 HEAD 恢复树及需保留 Index 树的 gitlink/嵌套仓库转换，
/// 彻底阻止内部 Hard Reset 递归删除嵌套仓库；合法未发生类型转换的既有子模块仍正常放行。
#[test]
fn r8_p0_01_stash_save_blocks_replacing_gitlink_and_nested_repo_with_head_file() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r7p001-d0");

        // === 子场景 A（报告主场景）：HEAD 跟踪普通文件 `vendor`，替换为嵌套仓库并暂存为 `160000` gitlink -> 默认 Stash Save 必须拒绝 ===
        {
            let repo = TempGitRepo::new("turret-m12-r8-r7p001-direct", true);
            repo.write_file("vendor", b"head-regular-file-vendor\n");
            repo.git_ok(&["add", "vendor"]);
            repo.git_ok(&["commit", "-m", "feat: track regular file vendor"]);

            fs::remove_file(repo.path().join("vendor")).expect("rm vendor file");
            let nested_vendor = repo.path().join("vendor");
            create_nested_repo_with_local_data(
                &repo.env_state,
                &nested_vendor,
                &repo.isolated_git_envs(),
            );
            repo.git_ok(&["add", "vendor"]);
            assert!(
                repo.git_stdout(&["ls-files", "--stage", "vendor"])
                    .starts_with("160000 "),
                "vendor MUST be staged as 160000 gitlink"
            );

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open direct gitlink stash repo");

            let err = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap.repo_id.clone(),
                    message: Some("should block deleting nested vendor".to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: "op-r8-r7p001-direct-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
            )
            .await
            .expect_err("Stash Save MUST block restoring HEAD regular file over staged gitlink vendor");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            let details = err.details.as_ref().expect("stash details");
            assert_eq!(details["reason"], "stash_save_gitlink_or_nested_repo_blocked");
            assert_nested_repo_intact(&nested_vendor);
            let list = crate::commands::repo_list_stashes_in_state(
                &app_state,
                StashListRequest {
                    repo_id: snap.repo_id.clone(),
                },
            )
            .await
            .expect("list stashes");
            assert!(list.stashes.is_empty());
        }

        // === 子场景 B：祖先路径 `vendor` 为 HEAD 普通文件，后代 `vendor/sub` 为暂存 gitlink -> `keepIndex=true` 同样必须拦截 ===
        {
            let repo = TempGitRepo::new("turret-m12-r8-r7p001-ancestor", true);
            repo.write_file("vendor", b"head-regular-file-vendor\n");
            repo.git_ok(&["add", "vendor"]);
            repo.git_ok(&["commit", "-m", "feat: track regular file vendor"]);

            repo.git_ok(&["rm", "vendor"]);
            let nested_sub = repo.path().join("vendor").join("sub");
            create_nested_repo_with_local_data(
                &repo.env_state,
                &nested_sub,
                &repo.isolated_git_envs(),
            );
            repo.git_ok(&["add", "vendor/sub"]);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open ancestor gitlink stash repo");

            let err = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap.repo_id.clone(),
                    message: Some("keep-index over ancestor gitlink".to_string()),
                    include_untracked: false,
                    keep_index: true,
                    operation_id: "op-r8-r7p001-ancestor-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
            )
            .await
            .expect_err("Stash Save (keepIndex=true) MUST block HEAD file vendor replacing vendor/sub gitlink");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                "stash_save_gitlink_or_nested_repo_blocked"
            );
            assert_nested_repo_intact(&nested_sub);
        }

        // === 子场景 C（正向对照）：HEAD 与 Index 均为同一 `160000` gitlink `sub`，仅修改无关文件 `normal.txt` -> 正常放行 ===
        {
            let repo = TempGitRepo::new("turret-m12-r8-r7p001-ok", true);
            let nested_sub = repo.path().join("sub");
            create_nested_repo_with_local_data(
                &repo.env_state,
                &nested_sub,
                &repo.isolated_git_envs(),
            );
            repo.write_file("normal.txt", b"v1\n");
            repo.git_ok(&["add", "sub", "normal.txt"]);
            repo.git_ok(&["commit", "-m", "feat: add valid gitlink sub and normal.txt"]);

            repo.write_file("normal.txt", b"v2-modified\n");

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open valid gitlink stash repo");

            let ok_resp = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap.repo_id.clone(),
                    message: Some("stash normal change alongside gitlink".to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: "op-r8-r7p001-valid-ok".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
            )
            .await
            .expect("Stash Save with stable gitlink MUST succeed");
            assert!(ok_resp.created_stash_oid.is_some());
            assert_eq!(repo.read_file("normal.txt"), b"v1\n");
            assert_nested_repo_intact(&nested_sub);
        }

        d0.assert_decoy_untouched();
    });
}

/// 严格创建测试用文件符号链接（W3A-R8-P1-01）：任意平台创建失败均立即显式失败，严禁静默 `return` 造成假绿。
fn create_file_symlink_strict(target: &Path, link: &Path, label: &str) {
    platform::create_file_symlink_for_test(target, link).unwrap_or_else(|err| {
        let host = platform::current_platform();
        panic!(
            "创建测试文件符号链接失败 [{label}] (host={host:?}, link='{}' -> target='{}'): {err}（禁止静默跳过；Windows 宿主需开启开发者模式或具备 SeCreateSymbolicLinkPrivilege）",
            link.display(),
            target.display()
        )
    });
}

/// 严格创建测试用目录符号链接或 Windows Junction（W3A-R8-P1-01）：任意平台创建失败均立即显式失败，严禁静默跳过。
fn create_dir_symlink_strict(target_dir: &Path, link: &Path, label: &str) {
    platform::create_dir_reparse_or_symlink_for_test(target_dir, link).unwrap_or_else(|err| {
        let host = platform::current_platform();
        panic!(
            "创建测试目录符号链接失败 [{label}] (host={host:?}, link='{}' -> target='{}'): {err}（禁止静默跳过）",
            link.display(),
            target_dir.display()
        )
    });
}

/// 在指定工作区运行隔离 Git 命令并要求成功返回（供 linked worktree 实测复用）
fn run_isolated_git_ok_in(
    env_state: &EnvFixState,
    worktree_dir: &Path,
    args: &[&str],
    isolated_envs: &[(OsString, OsString)],
) -> String {
    let out = build_isolated_test_git_cmd(env_state, worktree_dir, args, isolated_envs)
        .output()
        .unwrap_or_else(|err| panic!("git {:?} in '{}' spawn failed: {err}", args, worktree_dir.display()));
    assert!(
        out.status.success(),
        "git {:?} in '{}' failed: stdout={}, stderr={}",
        args,
        worktree_dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// W3A-R6-P0-03 & W3A-R8-P1-01（独立测试 1/4）：
/// 复现报告精确 C0..C5 历史，`core.attributesFile = rules` 文件符号链接在 C2 从 `rules-union` 切向 `rules-text`
/// （两份规则文件内容均未变化）时，多步 Revert Continue 必须 fail-closed 拒绝并保护 `secret.ign`。
#[test]
fn r8_p0_03_revert_continue_blocks_core_attributes_file_symlink_switch() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r6p003-filelink-d0");
        let repo = TempGitRepo::new("turret-m12-r8-r6p003-link", true);
        create_file_symlink_strict(
            Path::new("rules-union"),
            &repo.path().join("rules"),
            "c0 rules -> rules-union",
        );
        repo.write_file(".gitignore", b"secret.ign\n");
        repo.write_file("rules-union", b"b merge=union\n");
        repo.write_file("rules-text", b"b merge=text\n");
        repo.write_file("a", b"a0\n");
        repo.write_file("b", b"b0\n");
        repo.write_file("secret.ign", b"tracked-secret-from-c0\n");
        repo.git_ok(&[
            "add",
            ".gitignore",
            "rules-union",
            "rules-text",
            "rules",
            "a",
            "b",
        ]);
        repo.git_ok(&["add", "-f", "secret.ign"]);
        repo.git_ok(&["commit", "-m", "feat: c0 base symlink rules -> rules-union"]);

        // C1: 修改 `a`
        repo.write_file("a", b"a1\n");
        repo.git_ok(&["add", "a"]);
        repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // C2: 将符号链接 `rules` 改指向 `rules-text`（两份规则文件内容均未变化）
        fs::remove_file(repo.path().join("rules")).expect("rm old rules link");
        create_file_symlink_strict(
            Path::new("rules-text"),
            &repo.path().join("rules"),
            "c2 rules -> rules-text",
        );
        repo.git_ok(&["add", "rules"]);
        repo.git_ok(&["commit", "-m", "feat: c2 switch rules symlink to rules-text"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // C3: 修改 `b`
        repo.write_file("b", b"b1\n");
        repo.git_ok(&["add", "b"]);
        repo.git_ok(&["commit", "-m", "feat: c3 edit b"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // C4: 删除 `secret.ign`
        repo.git_ok(&["rm", "secret.ign"]);
        repo.git_ok(&["commit", "-m", "feat: c4 delete secret.ign"]);
        let c4_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // C5: 再次修改 `a` 与 `b` 的相同行
        repo.write_file("a", b"a5\n");
        repo.write_file("b", b"b5\n");
        repo.git_ok(&["add", "a", "b"]);
        repo.git_ok(&["commit", "-m", "feat: c5 edit a and b"]);
        let c5_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 配置 `core.attributesFile` 指向工作区中的 `rules` 符号链接，并重新生成本地 ignored `secret.ign`
        repo.git_ok(&["config", "--local", "core.attributesFile", "rules"]);
        assert!(
            repo.git_stdout(&["check-attr", "merge", "--", "b"])
                .contains("merge: text"),
            "Git MUST load symlink core.attributesFile = rules"
        );
        let local_secret = b"LOCAL_IGNORED_SECRET_MUST_NOT_BE_CLOBBERED\n";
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
            .expect("open symlink attr repo");

        let cont_err = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap.repo_id.clone(),
                operation_id: "op-r8-r6p003-symlink-blocked".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: Some(snap.index_version),
            },
        )
        .await
        .expect_err("Revert Continue MUST fail-closed when core.attributesFile symlink target changes in C2");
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
            fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo after"),
            todo_before
        );
        assert_eq!(repo.read_file("secret.ign"), local_secret);

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-03 & W3A-R8-P1-01（独立测试 2/4）：
/// `core.attributesFile` 经过中间目录符号链接（`attr_dir/rules`）且后续步骤切换 `attr_dir` 指向时必须 fail-closed 拒绝。
#[test]
fn r8_p0_03_revert_continue_blocks_intermediate_dir_symlink_switch() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r6p003-dirlink-d0");
        let dir_repo = TempGitRepo::new("turret-m12-r8-r6p003-dirlink", true);
        dir_repo.write_file(".gitignore", b"secret.ign\n");
        dir_repo.write_file("dir_union/rules", b"b merge=union\n");
        dir_repo.write_file("dir_text/rules", b"b merge=text\n");
        create_dir_symlink_strict(
            Path::new("dir_union"),
            &dir_repo.path().join("attr_dir"),
            "c0 attr_dir -> dir_union",
        );
        dir_repo.write_file("a", b"a0\n");
        dir_repo.write_file("b", b"b0\n");
        dir_repo.write_file("secret.ign", b"tracked-dir-secret\n");
        dir_repo.git_ok(&[
            "add",
            ".gitignore",
            "dir_union/rules",
            "dir_text/rules",
            "attr_dir",
            "a",
            "b",
        ]);
        dir_repo.git_ok(&["add", "-f", "secret.ign"]);
        dir_repo.git_ok(&["commit", "-m", "feat: c0 dir symlink"]);

        dir_repo.write_file("a", b"a1\n");
        dir_repo.git_ok(&["add", "a"]);
        dir_repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
        let dc1 = dir_repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let attr_dir_path = dir_repo.path().join("attr_dir");
        if fs::remove_file(&attr_dir_path).is_err() {
            fs::remove_dir(&attr_dir_path).expect("rm old attr_dir link");
        }
        create_dir_symlink_strict(
            Path::new("dir_text"),
            &attr_dir_path,
            "c2 attr_dir -> dir_text",
        );
        dir_repo.git_ok(&["add", "attr_dir"]);
        dir_repo.git_ok(&["commit", "-m", "feat: c2 switch attr_dir symlink"]);
        let dc2 = dir_repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        dir_repo.write_file("b", b"b1\n");
        dir_repo.git_ok(&["add", "b"]);
        dir_repo.git_ok(&["commit", "-m", "feat: c3 edit b"]);
        let dc3 = dir_repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        dir_repo.git_ok(&["rm", "secret.ign"]);
        dir_repo.git_ok(&["commit", "-m", "feat: c4 rm secret.ign"]);
        let dc4 = dir_repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        dir_repo.write_file("a", b"a5\n");
        dir_repo.write_file("b", b"b5\n");
        dir_repo.git_ok(&["add", "a", "b"]);
        dir_repo.git_ok(&["commit", "-m", "feat: c5 edit a and b"]);
        let dc5 = dir_repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        dir_repo.git_ok(&["config", "--local", "core.attributesFile", "attr_dir/rules"]);
        let dir_secret = b"DIR_SYMLINK_LOCAL_SECRET\n";
        dir_repo.write_file("secret.ign", dir_secret);
        let dir_rev_out = build_isolated_test_git_cmd(
            &dir_repo.env_state,
            dir_repo.path(),
            &["revert", "--no-edit", &dc1, &dc2, &dc3, &dc4],
            &dir_repo.isolated_git_envs(),
        )
        .output()
        .expect("start dir symlink revert");
        assert!(!dir_rev_out.status.success());
        dir_repo.write_file("a", b"a-dir-resolved\n");
        dir_repo.git_ok(&["add", "a"]);

        let idx_before = fs::read(dir_repo.path().join(".git").join("index")).expect("idx");
        let dir_state = d0.create_app_state(dir_repo.isolated_git_envs());
        let (_dir_handle, dir_snap) = dir_state
            .repo_manager
            .open_repo_handle(dir_repo.path(), None)
            .await
            .expect("open dir symlink repo");
        let dir_err = crate::commands::repo_revert_continue_in_state(
            &dir_state,
            RevertContinueRequest {
                repo_id: dir_snap.repo_id.clone(),
                operation_id: "op-r8-r6p003-dirlink-blocked".to_string(),
                expected_state_version: dir_snap.state_version,
                expected_index_version: Some(dir_snap.index_version),
            },
        )
        .await
        .expect_err("Revert Continue MUST fail-closed when intermediate directory symlink component changes");
        assert_eq!(dir_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            dir_err.details.as_ref().expect("dir details")["reason"],
            "revert_continue_subsequent_steps_unverifiable"
        );
        assert_eq!(dir_repo.git_stdout(&["rev-parse", "HEAD"]).trim(), dc5);
        assert_eq!(
            fs::read(dir_repo.path().join(".git").join("index")).expect("idx after"),
            idx_before
        );
        assert_eq!(dir_repo.read_file("secret.ign"), dir_secret);

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-03 & W3A-R8-P1-01（独立测试 3/4）：
/// `core.attributesFile` 指向循环符号链接时，多步 Revert Continue 必须 fail-closed 拒绝。
#[test]
fn r8_p0_03_revert_continue_blocks_cyclic_core_attributes_file_symlink() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r6p003-loop-d0");
        let repo = TempGitRepo::new("turret-m12-r8-r6p003-loop-repo", true);
        repo.write_file("a.txt", b"a0\n");
        repo.write_file("b.txt", b"b0\n");
        repo.git_ok(&["add", "a.txt", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c0 base"]);

        repo.write_file("a.txt", b"a1\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("b.txt", b"b1\n");
        repo.git_ok(&["add", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c2 edit b"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("a.txt", b"a3\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c3 edit a conflict"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let rev_out = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["revert", "--no-edit", &c1_oid, &c2_oid],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("start multi revert loop");
        assert!(!rev_out.status.success(), "must pause on C1 conflict");
        repo.write_file("a.txt", b"a-resolved\n");
        repo.git_ok(&["add", "a.txt"]);

        let loop_dir = ExclusiveTempDir::new_or_panic("turret-r8-r6p003-loop");
        let loop_a = loop_dir.path().join("loop_a");
        let loop_b = loop_dir.path().join("loop_b");
        create_file_symlink_strict(&loop_b, &loop_a, "cyclic loop_a -> loop_b");
        create_file_symlink_strict(&loop_a, &loop_b, "cyclic loop_b -> loop_a");
        let loop_a_str = loop_a.to_string_lossy().into_owned();
        repo.git_ok(&["config", "--local", "core.attributesFile", &loop_a_str]);

        let idx_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
        let todo_before =
            fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo");

        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (_handle, snap_loop) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open loop repo");
        let loop_err = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap_loop.repo_id.clone(),
                operation_id: "op-r8-r6p003-loop-blocked".to_string(),
                expected_state_version: snap_loop.state_version,
                expected_index_version: Some(snap_loop.index_version),
            },
        )
        .await
        .expect_err("Revert Continue MUST fail-closed on cyclic core.attributesFile symlink");
        assert_eq!(loop_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            loop_err.details.as_ref().expect("loop details")["reason"],
            "revert_continue_subsequent_steps_unverifiable"
        );
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
        assert_eq!(
            fs::read(repo.path().join(".git").join("index")).expect("idx after"),
            idx_before
        );
        assert_eq!(
            fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo after"),
            todo_before
        );

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-03 & W3A-R8-P1-01（独立测试 4/4，零符号链接依赖）：
/// `core.attributesFile` 指向工作区外普通静态文件且无冲突覆盖时，多步 Revert Continue 必须独立运行并正常放行。
#[test]
fn r8_p0_03_revert_continue_allows_external_static_core_attributes_file() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r6p003-ext-d0");
        let repo = TempGitRepo::new("turret-m12-r8-r6p003-ext-ok", true);
        let ext_dir = ExclusiveTempDir::new_or_panic("turret-r8-r6p003-ext-attr");
        let ext_attr = ext_dir.path().join("global.gitattributes");
        fs::write(&ext_attr, b"*.md text\n").expect("write external attr");
        let ext_str = ext_attr.to_string_lossy().into_owned();
        repo.git_ok(&["config", "--local", "core.attributesFile", &ext_str]);

        repo.write_file("a.txt", b"a0\n");
        repo.write_file("b.txt", b"b0\n");
        repo.git_ok(&["add", "a.txt", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c0 base"]);

        repo.write_file("a.txt", b"a1\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("b.txt", b"b1\n");
        repo.git_ok(&["add", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c2 edit b"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("a.txt", b"a3\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c3 edit a again"]);

        let rev_out = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["revert", "--no-edit", &c1_oid, &c2_oid],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("start multi revert ext ok");
        assert!(!rev_out.status.success(), "must pause on C1");
        repo.write_file("a.txt", b"a-resolved\n");
        repo.git_ok(&["add", "a.txt"]);

        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (_handle, snap) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open ext ok repo");

        let ok_resp = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap.repo_id.clone(),
                operation_id: "op-r8-r6p003-ext-ok".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: Some(snap.index_version),
            },
        )
        .await
        .expect("Revert Continue with external static core.attributesFile MUST succeed");
        assert!(!ok_resp.has_conflicts);
        assert_eq!(ok_resp.snapshot.operation_kind, RepoOperationKind::None);
        assert_eq!(repo.read_file("b.txt"), b"b0\n");

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-03（Round 9 未闭合点 A 真实 Git 回归）：
/// `git config --path --null --get core.attributesFile` 仅剥离 NUL 协议终止符、严禁裁剪首尾 ASCII 空白，
/// 精准监控带合法前导空格（`" rules"` 符号链接切换）及带合法尾随空格（`"rules "`，POSIX 文件系统）的属性路径。
#[test]
fn r9_p0_03_revert_continue_preserves_leading_and_trailing_space_core_attributes_file() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r9-space-attr-d0");

        // === 子场景 A（全平台）：带前导空格的 `core.attributesFile = " rules"` 符号链接在 C2 切换目标 ===
        {
            let repo = TempGitRepo::new("turret-m12-r9-leading-space-attr", true);
            create_file_symlink_strict(
                Path::new("rules-union"),
                &repo.path().join(" rules"),
                "c0 leading-space ' rules' -> rules-union",
            );
            repo.write_file(".gitignore", b"secret.ign\n");
            repo.write_file("rules-union", b"b merge=union\n");
            repo.write_file("rules-text", b"b merge=text\n");
            repo.write_file("a", b"a0\n");
            repo.write_file("b", b"b0\n");
            repo.write_file("secret.ign", b"tracked-secret-leading-space\n");
            repo.git_ok(&[
                "add",
                ".gitignore",
                "rules-union",
                "rules-text",
                " rules",
                "a",
                "b",
            ]);
            repo.git_ok(&["add", "-f", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base leading-space rules symlink"]);

            repo.write_file("a", b"a1\n");
            repo.git_ok(&["add", "a"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            fs::remove_file(repo.path().join(" rules")).expect("rm old leading-space link");
            create_file_symlink_strict(
                Path::new("rules-text"),
                &repo.path().join(" rules"),
                "c2 leading-space ' rules' -> rules-text",
            );
            repo.git_ok(&["add", " rules"]);
            repo.git_ok(&["commit", "-m", "feat: c2 switch leading-space rules symlink"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("b", b"b1\n");
            repo.git_ok(&["add", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit b"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["rm", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c4 rm secret.ign"]);
            let c4_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a", b"a5\n");
            repo.write_file("b", b"b5\n");
            repo.git_ok(&["add", "a", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c5 edit a and b"]);
            let c5_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["config", "--local", "core.attributesFile", " rules"]);
            let attr_probe = repo.git_stdout(&["check-attr", "merge", "--", "b"]);
            assert!(
                attr_probe.contains("merge: text"),
                "Git MUST resolve leading-space core.attributesFile = \" rules\", got: {attr_probe}"
            );
            let local_secret = b"LEADING_SPACE_ATTR_LOCAL_SECRET\n";
            repo.write_file("secret.ign", local_secret);

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid, &c3_oid, &c4_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start leading-space multi revert");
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
                .expect("open leading-space repo");

            let err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r9-r6p003-leading-space-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST fail-closed when leading-space core.attributesFile ' rules' changes");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                "revert_continue_subsequent_steps_unverifiable"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c5_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx after"),
                idx_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo after"),
                todo_before
            );
            assert_eq!(repo.read_file("secret.ign"), local_secret);
        }

        // === 子场景 B（POSIX）：带尾随空格的普通属性文件 `core.attributesFile = "rules "` 在 C2 被修改 ===
        if platform::current_platform() == PlatformTarget::Windows {
            eprintln!(
                "[M12-PLATFORM-NOT-APPLICABLE][W3A-R6-P0-03] 当前宿主为 Windows（NTFS 禁止普通文件名以尾随空格结尾），跳过 \"rules \" 尾随空格子场景；未覆盖范围：尾随空格 core.attributesFile 仅在 POSIX（macOS/Linux）实测，前导空格子场景 A 已在全平台实测"
            );
        } else {
            let repo = TempGitRepo::new("turret-m12-r9-trailing-space-attr", true);
            repo.write_file(".gitignore", b"secret.ign\n");
            repo.write_file("rules ", b"b merge=union\n");
            repo.write_file("a", b"a0\n");
            repo.write_file("b", b"b0\n");
            repo.write_file("secret.ign", b"tracked-secret-trailing-space\n");
            repo.git_ok(&["add", ".gitignore", "rules ", "a", "b"]);
            repo.git_ok(&["add", "-f", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base trailing-space rules"]);

            repo.write_file("a", b"a1\n");
            repo.git_ok(&["add", "a"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("rules ", b"b merge=text\n");
            repo.git_ok(&["add", "rules "]);
            repo.git_ok(&["commit", "-m", "feat: c2 edit trailing-space rules"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("b", b"b1\n");
            repo.git_ok(&["add", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit b"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["rm", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c4 rm secret.ign"]);
            let c4_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a", b"a5\n");
            repo.write_file("b", b"b5\n");
            repo.git_ok(&["add", "a", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c5 edit a and b"]);
            let c5_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["config", "--local", "core.attributesFile", "rules "]);
            let attr_probe = repo.git_stdout(&["check-attr", "merge", "--", "b"]);
            assert!(
                attr_probe.contains("merge: text"),
                "Git MUST resolve trailing-space core.attributesFile = \"rules \", got: {attr_probe}"
            );
            let local_secret = b"TRAILING_SPACE_ATTR_LOCAL_SECRET\n";
            repo.write_file("secret.ign", local_secret);

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid, &c3_oid, &c4_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start trailing-space multi revert");
            assert!(!rev_out.status.success(), "must pause on C1 conflict");
            repo.write_file("a", b"a-resolved\n");
            repo.git_ok(&["add", "a"]);

            let idx_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open trailing-space repo");

            let err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r9-r6p003-trailing-space-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST fail-closed when trailing-space core.attributesFile 'rules ' changes");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                "revert_continue_subsequent_steps_unverifiable"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c5_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx after"),
                idx_before
            );
            assert_eq!(repo.read_file("secret.ign"), local_secret);
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P0-03（Round 9 未闭合点 B 真实 Git 回归）：
/// 统一对 Git 实际生效的共享 `info/attributes` 执行逐分量符号链接追踪，覆盖：
/// - A. `.git/info` 为目录符号链接，末级 `attributes` 为普通文件；
/// - B. `.git/info` 为目录符号链接，冲突暂停时目标 `attributes` 暂不存在且后续步骤将恢复它；
/// - C. linked worktree 共享 `<common_dir>/info` 为目录符号链接指向工作区内属性目录；
/// - D. `.git/info` 为循环符号链接时 fail-closed 拒绝 Continue。
#[test]
fn r9_p0_03_revert_continue_tracks_info_dir_symlink_and_shared_worktree_info_attributes() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r9-info-dirlink-d0");

        // === 子场景 A：`.git/info` 为目录符号链接 -> `../attr_dir`，末级 `attributes` 全程为普通文件 ===
        {
            let repo = TempGitRepo::new("turret-m12-r9-info-dirlink-file", true);
            repo.write_file(".gitignore", b"secret.ign\n");
            repo.write_file("attr_dir/attributes", b"b merge=union\n");
            repo.write_file("a", b"a0\n");
            repo.write_file("b", b"b0\n");
            repo.write_file("secret.ign", b"tracked-secret-info-dirlink\n");
            repo.git_ok(&["add", ".gitignore", "attr_dir/attributes", "a", "b"]);
            repo.git_ok(&["add", "-f", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base attr_dir/attributes"]);

            repo.write_file("a", b"a1\n");
            repo.git_ok(&["add", "a"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("attr_dir/attributes", b"b merge=text\n");
            repo.git_ok(&["add", "attr_dir/attributes"]);
            repo.git_ok(&["commit", "-m", "feat: c2 switch attr_dir/attributes to merge=text"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("b", b"b1\n");
            repo.git_ok(&["add", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit b"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["rm", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c4 rm secret.ign"]);
            let c4_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a", b"a5\n");
            repo.write_file("b", b"b5\n");
            repo.git_ok(&["add", "a", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c5 edit a and b"]);
            let c5_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let git_info = repo.path().join(".git").join("info");
            if git_info.exists() {
                fs::remove_dir_all(&git_info).expect("remove original .git/info");
            }
            create_dir_symlink_strict(
                &repo.path().join("attr_dir"),
                &git_info,
                ".git/info -> attr_dir",
            );
            assert!(
                !fs::symlink_metadata(git_info.join("attributes"))
                    .expect("meta info/attributes")
                    .file_type()
                    .is_symlink(),
                "leaf info/attributes MUST be a regular file, not a symlink"
            );
            assert!(
                repo.git_stdout(&["check-attr", "merge", "--", "b"])
                    .contains("merge: text"),
                "Git MUST load symlinked .git/info/attributes"
            );

            let local_secret = b"INFO_DIRLINK_REGULAR_FILE_SECRET\n";
            repo.write_file("secret.ign", local_secret);

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid, &c3_oid, &c4_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start info dirlink multi revert");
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
                .expect("open info dirlink repo");

            let err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r9-r6p003-info-dirlink-regular".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST fail-closed when .git/info is a dir symlink to worktree attr_dir");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                "revert_continue_subsequent_steps_unverifiable"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c5_oid);
            assert_eq!(
                fs::read(repo.path().join(".git").join("index")).expect("idx after"),
                idx_before
            );
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo after"),
                todo_before
            );
            assert_eq!(repo.read_file("secret.ign"), local_secret);
        }

        // === 子场景 B：`.git/info` 为目录符号链接，当前目标 `attr_dir/attributes` 暂不存在，C2 Revert 将重建它 ===
        {
            let repo = TempGitRepo::new("turret-m12-r9-info-dirlink-missing", true);
            repo.write_file(".gitignore", b"secret.ign\n");
            repo.write_file("attr_dir/keep.txt", b"keep dir alive\n");
            repo.write_file("attr_dir/attributes", b"b merge=union\n");
            repo.write_file("a", b"a0\n");
            repo.write_file("b", b"b0\n");
            repo.write_file("secret.ign", b"tracked-secret-info-missing\n");
            repo.git_ok(&[
                "add",
                ".gitignore",
                "attr_dir/keep.txt",
                "attr_dir/attributes",
                "a",
                "b",
            ]);
            repo.git_ok(&["add", "-f", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base attr_dir/attributes"]);

            repo.write_file("a", b"a1\n");
            repo.git_ok(&["add", "a"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            // C2 删除 `attr_dir/attributes`，因此在 C5 与冲突暂停时目标属性文件暂不存在
            repo.git_ok(&["rm", "attr_dir/attributes"]);
            repo.git_ok(&["commit", "-m", "feat: c2 remove attr_dir/attributes"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("b", b"b1\n");
            repo.git_ok(&["add", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit b"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.git_ok(&["rm", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c4 rm secret.ign"]);
            let c4_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a", b"a5\n");
            repo.write_file("b", b"b5\n");
            repo.git_ok(&["add", "a", "b"]);
            repo.git_ok(&["commit", "-m", "feat: c5 edit a and b"]);
            let c5_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let git_info = repo.path().join(".git").join("info");
            if git_info.exists() {
                fs::remove_dir_all(&git_info).expect("remove original .git/info");
            }
            create_dir_symlink_strict(
                &repo.path().join("attr_dir"),
                &git_info,
                ".git/info -> attr_dir (missing target attributes)",
            );
            assert!(
                !git_info.join("attributes").exists(),
                "info/attributes MUST NOT exist yet before Revert Continue"
            );

            let local_secret = b"INFO_DIRLINK_MISSING_TARGET_SECRET\n";
            repo.write_file("secret.ign", local_secret);

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid, &c3_oid, &c4_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start info missing-target multi revert");
            assert!(!rev_out.status.success(), "must pause on C1 conflict");
            repo.write_file("a", b"a-resolved\n");
            repo.git_ok(&["add", "a"]);

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open info missing-target repo");

            let err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r9-r6p003-info-dirlink-missing".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST fail-closed even when symlinked .git/info/attributes does not exist yet");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                "revert_continue_subsequent_steps_unverifiable"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c5_oid);
            assert_eq!(repo.read_file("secret.ign"), local_secret);
        }

        // === 子场景 C：linked worktree 共享 `<common_dir>/info` 为目录符号链接指向 linked worktree 内的 `attr_dir` ===
        {
            let main_repo = TempGitRepo::new("turret-m12-r9-info-wt-main", true);
            main_repo.write_file("init.txt", b"init\n");
            main_repo.git_ok(&["add", "init.txt"]);
            main_repo.git_ok(&["commit", "-m", "feat: main init"]);

            let wt_root_guard = ExclusiveTempDir::new_or_panic("turret-m12-r9-info-wt-holder");
            let wt_dir = wt_root_guard.path().join("linked-wt");
            let wt_dir_str = wt_dir.to_string_lossy().into_owned();
            main_repo.git_ok(&["worktree", "add", "-b", "wt-attr-branch", &wt_dir_str, "HEAD"]);
            let iso_envs = main_repo.isolated_git_envs();

            fs::write(wt_dir.join(".gitignore"), b"secret.ign\n").expect("write wt .gitignore");
            fs::create_dir_all(wt_dir.join("attr_dir")).expect("mkdir wt attr_dir");
            fs::write(wt_dir.join("attr_dir").join("attributes"), b"b merge=union\n")
                .expect("write wt attributes c0");
            fs::write(wt_dir.join("a"), b"a0\n").expect("write wt a0");
            fs::write(wt_dir.join("b"), b"b0\n").expect("write wt b0");
            fs::write(wt_dir.join("secret.ign"), b"wt-tracked-secret\n").expect("write wt secret");
            run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["add", ".gitignore", "attr_dir/attributes", "a", "b"],
                &iso_envs,
            );
            run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["add", "-f", "secret.ign"], &iso_envs);
            run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["commit", "-m", "feat: wt c0 base"],
                &iso_envs,
            );

            fs::write(wt_dir.join("a"), b"a1\n").expect("write wt a1");
            run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["add", "a"], &iso_envs);
            run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["commit", "-m", "feat: wt c1 edit a"],
                &iso_envs,
            );
            let c1_oid = run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["rev-parse", "HEAD"], &iso_envs)
                .trim()
                .to_string();

            fs::write(wt_dir.join("attr_dir").join("attributes"), b"b merge=text\n")
                .expect("write wt attributes c2");
            run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["add", "attr_dir/attributes"],
                &iso_envs,
            );
            run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["commit", "-m", "feat: wt c2 edit attr_dir/attributes"],
                &iso_envs,
            );
            let c2_oid = run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["rev-parse", "HEAD"], &iso_envs)
                .trim()
                .to_string();

            fs::write(wt_dir.join("b"), b"b1\n").expect("write wt b1");
            run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["add", "b"], &iso_envs);
            run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["commit", "-m", "feat: wt c3 edit b"],
                &iso_envs,
            );
            let c3_oid = run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["rev-parse", "HEAD"], &iso_envs)
                .trim()
                .to_string();

            run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["rm", "secret.ign"], &iso_envs);
            run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["commit", "-m", "feat: wt c4 rm secret.ign"],
                &iso_envs,
            );
            let c4_oid = run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["rev-parse", "HEAD"], &iso_envs)
                .trim()
                .to_string();

            fs::write(wt_dir.join("a"), b"a5\n").expect("write wt a5");
            fs::write(wt_dir.join("b"), b"b5\n").expect("write wt b5");
            run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["add", "a", "b"], &iso_envs);
            run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["commit", "-m", "feat: wt c5 edit a and b"],
                &iso_envs,
            );
            let c5_oid = run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["rev-parse", "HEAD"], &iso_envs)
                .trim()
                .to_string();

            // 将主仓共享 `<common_dir>/info` 替换为指向 linked worktree 内 `attr_dir` 的目录符号链接
            let common_info = main_repo.path().join(".git").join("info");
            if common_info.exists() {
                fs::remove_dir_all(&common_info).expect("remove common_dir/info");
            }
            create_dir_symlink_strict(
                &wt_dir.join("attr_dir"),
                &common_info,
                "common_dir/info -> linked-wt/attr_dir",
            );
            let wt_attr_probe = run_isolated_git_ok_in(
                &main_repo.env_state,
                &wt_dir,
                &["check-attr", "merge", "--", "b"],
                &iso_envs,
            );
            assert!(
                wt_attr_probe.contains("merge: text"),
                "linked worktree MUST load shared common_dir/info/attributes, got: {wt_attr_probe}"
            );

            let wt_secret = b"LINKED_WORKTREE_SHARED_INFO_SECRET\n";
            fs::write(wt_dir.join("secret.ign"), wt_secret).expect("write wt local secret");

            let rev_out = build_isolated_test_git_cmd(
                &main_repo.env_state,
                &wt_dir,
                &["revert", "--no-edit", &c1_oid, &c2_oid, &c3_oid, &c4_oid],
                &iso_envs,
            )
            .output()
            .expect("start wt multi revert");
            assert!(!rev_out.status.success(), "wt must pause on C1 conflict");
            fs::write(wt_dir.join("a"), b"a-wt-resolved\n").expect("resolve wt a");
            run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["add", "a"], &iso_envs);

            let app_state = d0.create_app_state(iso_envs.clone());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(&wt_dir, None)
                .await
                .expect("open linked worktree repo");
            let err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r9-r6p003-wt-common-info-dirlink".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("linked worktree Revert Continue MUST track shared common_dir/info symlink and fail-closed");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                "revert_continue_subsequent_steps_unverifiable"
            );
            assert_eq!(
                run_isolated_git_ok_in(&main_repo.env_state, &wt_dir, &["rev-parse", "HEAD"], &iso_envs).trim(),
                c5_oid
            );
            assert_eq!(
                fs::read(wt_dir.join("secret.ign")).expect("read wt secret"),
                wt_secret
            );
        }

        // === 子场景 D：`.git/info` 指向循环符号链接时必须 fail-closed 拒绝 Continue ===
        {
            let repo = TempGitRepo::new("turret-m12-r9-info-loop", true);
            repo.write_file("a.txt", b"a0\n");
            repo.write_file("b.txt", b"b0\n");
            repo.git_ok(&["add", "a.txt", "b.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("a.txt", b"a1\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("b.txt", b"b1\n");
            repo.git_ok(&["add", "b.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2 edit b"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a3\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit a conflict"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start info loop revert");
            assert!(!rev_out.status.success(), "must pause on C1 conflict");
            repo.write_file("a.txt", b"a-resolved\n");
            repo.git_ok(&["add", "a.txt"]);

            let git_info = repo.path().join(".git").join("info");
            if git_info.exists() {
                fs::remove_dir_all(&git_info).expect("remove original .git/info");
            }
            let loop_dir = ExclusiveTempDir::new_or_panic("turret-r9-info-loop-links");
            let loop_a = loop_dir.path().join("info_a");
            let loop_b = loop_dir.path().join("info_b");
            create_file_symlink_strict(&loop_b, &loop_a, "info_a -> info_b");
            create_file_symlink_strict(&loop_a, &loop_b, "info_b -> info_a");
            create_file_symlink_strict(&loop_a, &git_info, ".git/info -> loop_a");

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open info loop repo");

            let err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r9-r6p003-info-loop-blocked".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Continue MUST fail-closed when .git/info is a cyclic symlink");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                "revert_continue_subsequent_steps_unverifiable"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R7-P1-02（Round 9 实仓反例补充）：
/// 真实 Git 仓库的 `.git/sequencer/todo` 含非法非 `revert` 指令（如 `pick`）时，多步 Revert Continue 必须 fail-closed 拒绝。
#[test]
fn r9_p1_02_revert_continue_rejects_non_revert_sequencer_todo_instruction_in_real_repo() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r9-bad-todo-d0");
        let repo = TempGitRepo::new("turret-m12-r9-bad-todo-repo", true);
        repo.write_file("a.txt", b"a0\n");
        repo.write_file("b.txt", b"b0\n");
        repo.git_ok(&["add", "a.txt", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c0 base"]);

        repo.write_file("a.txt", b"a1\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("b.txt", b"b1\n");
        repo.git_ok(&["add", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c2 edit b"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("a.txt", b"a3\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c3 edit a conflict"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let rev_out = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["revert", "--no-edit", &c1_oid, &c2_oid],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("start bad todo multi revert");
        assert!(!rev_out.status.success(), "must pause on C1 conflict");
        repo.write_file("a.txt", b"a-resolved\n");
        repo.git_ok(&["add", "a.txt"]);

        let todo_path = repo.path().join(".git").join("sequencer").join("todo");
        let tampered_todo = format!("revert {c1_oid} # c1\npick {c2_oid} # disallowed pick\n");
        fs::write(&todo_path, tampered_todo.as_bytes()).expect("write tampered sequencer/todo");

        let idx_before = fs::read(repo.path().join(".git").join("index")).expect("idx");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (_handle, snap) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open bad todo repo");

        let err = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap.repo_id.clone(),
                operation_id: "op-r9-r7p102-bad-todo-blocked".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: Some(snap.index_version),
            },
        )
        .await
        .expect_err("Revert Continue MUST fail-closed on non-revert sequencer/todo instruction");
        assert_eq!(err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            err.details.as_ref().expect("details")["reason"],
            "revert_continue_subsequent_steps_unverifiable"
        );
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
        assert_eq!(
            fs::read(repo.path().join(".git").join("index")).expect("idx after"),
            idx_before
        );
        assert_eq!(
            fs::read(&todo_path).expect("todo after"),
            tampered_todo.as_bytes()
        );

        d0.assert_decoy_untouched();
    });
}

/// W3A-R7-P0-02：稀疏检出（`SKIP_WORKTREE`）下执行 `stash pop --index` 时，
/// 若 `in/a` 有暂存修改且范围外 `out/b` 有工作区独有修改导致 Git 跳过物化 `out/b`，必须禁止自动 Drop 并保留原 Stash；
/// 仅修改稀疏范围内文件的 Stash Pop 正常完成并删除备份。
#[test]
fn r8_p0_02_sparse_checkout_stash_pop_preserves_stash_when_worktree_change_not_restored() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r7p002-d0");
        let repo = TempGitRepo::new("turret-m12-r8-r7p002-sparse", true);
        repo.write_file("in/a", b"A-head\n");
        repo.write_file("out/b", b"C-head\n");
        repo.git_ok(&["add", "in/a", "out/b"]);
        repo.git_ok(&["commit", "-m", "feat: c0 base in/a and out/b"]);

        // 1. 全量检出下构造报告精确 Stash：`in/a` 暂存 B（HEAD=A, Index=B, WT=B），`out/b` 独有未暂存 D（HEAD=C, Index=C, WT=D）
        repo.write_file("in/a", b"B-staged\n");
        repo.git_ok(&["add", "in/a"]);
        repo.write_file("out/b", b"D-unique-worktree-only\n");
        repo.git_ok(&["stash", "push", "-m", "sparse-pop-mixed-stash"]);
        let stash_oid = repo
            .git_stdout(&["rev-parse", "refs/stash"])
            .trim()
            .to_ascii_lowercase();

        // 2. 在同一 HEAD 上启用稀疏检出，只检出 `in` 目录，使 `out/b` 带 SKIP_WORKTREE 且从磁盘消失
        repo.git_ok(&["sparse-checkout", "init", "--cone"]);
        repo.git_ok(&["sparse-checkout", "set", "in"]);
        assert!(repo.path().join("in").join("a").exists());
        assert!(
            !repo.path().join("out").join("b").exists(),
            "out/b MUST be unmaterialized under sparse-checkout"
        );

        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open sparse repo");

        // 3. 反向：执行 Pop (`restoreIndex=true`) -> Git 返回 0 但跳过恢复 `out/b` 的独有修改 D -> 必须禁止 Drop 并保留原 Stash！
        let pop_resp = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: true,
                operation_id: "op-r8-r7p002-sparse-pop-preserve".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
        )
        .await
        .expect("Sparse Pop should return structured preserved outcome rather than dropping backup");
        assert!(!pop_resp.stash_dropped, "MUST NOT drop stash when out/b D is not restored");
        assert!(pop_resp.stash_preserved, "original stash MUST remain preserved");
        assert_eq!(pop_resp.drop_status, StashDropStatus::Preserved);
        let drop_err = pop_resp
            .drop_error
            .as_ref()
            .expect("drop_error MUST explain incomplete sparse restore");
        assert_eq!(drop_err.code, AppErrorCode::RepoConflict);
        let d = drop_err.details.as_ref().expect("drop_err details");
        assert_eq!(d["reason"], "stash_pop_sparse_worktree_restore_incomplete");
        assert!(
            d["incompletePaths"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v.as_str().is_some_and(|s| s.contains("out/b")))),
            "incompletePaths MUST identify out/b: {d:?}"
        );
        // 实证原 Stash 仍在列表中且 `out/b` 独有内容 D 完整可取回
        let list_after = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes after sparse pop");
        assert!(
            list_after.stashes.iter().any(|e| e.stash_oid == stash_oid),
            "preserved stash OID must still be present in stash list"
        );
        assert_eq!(
            repo.git_stdout(&["show", &format!("{stash_oid}:out/b")]),
            "D-unique-worktree-only\n"
        );

        // 4. 正向对照：清理并创建一个仅修改稀疏范围内 `in/a` 的 Stash -> Pop (`restoreIndex=true`) 必须成功并自动 Drop
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        repo.write_file("in/a", b"B-in-only-staged\n");
        repo.git_ok(&["add", "in/a"]);
        repo.git_ok(&["stash", "push", "-m", "in-only-stash"]);
        let in_only_oid = repo
            .git_stdout(&["rev-parse", "refs/stash"])
            .trim()
            .to_ascii_lowercase();
        assert_ne!(in_only_oid, stash_oid);

        let snap_ok = handle.refresh_snapshot(None).await.expect("refresh ok");
        let ok_pop = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_ok.repo_id.clone(),
                expected_stash_oid: in_only_oid.clone(),
                restore_index: true,
                operation_id: "op-r8-r7p002-sparse-pop-in-only-ok".to_string(),
                expected_state_version: snap_ok.state_version,
                expected_index_version: snap_ok.index_version,
            },
        )
        .await
        .expect("Sparse Pop touching only materialized in/a MUST succeed and drop");
        assert!(ok_pop.stash_dropped);
        assert!(!ok_pop.stash_preserved);
        assert_eq!(ok_pop.drop_status, StashDropStatus::Dropped);
        assert!(ok_pop.drop_error.is_none());
        assert_eq!(repo.read_file("in/a"), b"B-in-only-staged\n");
        assert_eq!(repo.git_stdout(&["show", ":in/a"]), "B-in-only-staged\n");

        d0.assert_decoy_untouched();
    });
}

/// W3A-R6-P1-03：强推凭据日志保护统一拦截查询串敏感参数、域账号与带密码 SCP，
/// 并在真实端到端测试中实证断言 Trace2 临时文件在被拒路径不产生、在正常推送路径绝不含假凭据。
#[test]
fn r8_p1_03_force_push_blocks_query_tokens_domain_users_and_asserts_trace2_clean() {
    // 1. 纯校验与参数构造层：覆盖查询串敏感键、域账号反斜杠、编码绕过与带密码 SCP
    let secret_cases = [
        (
            "https://example.com/org/repo.git?access_token=FAKE_QUERY_TOKEN_01",
            "FAKE_QUERY_TOKEN_01",
        ),
        (
            "https://example.com/org/repo.git?foo=1&token=FAKE_QUERY_TOKEN_02",
            "FAKE_QUERY_TOKEN_02",
        ),
        (
            "https://example.com/org/repo.git?api_key=FAKE_APIKEY_03",
            "FAKE_APIKEY_03",
        ),
        (
            "https://example.com/org/repo.git?password=FAKE_PWD_04",
            "FAKE_PWD_04",
        ),
        (
            "https://example.com/org/repo.git?auth=FAKE_AUTH_05",
            "FAKE_AUTH_05",
        ),
        (
            "https://example.com/org/repo.git?sig=FAKE_SIG_06",
            "FAKE_SIG_06",
        ),
        (
            "https://example.com/org/repo.git?access%5Ftoken=FAKE_ENC_TOKEN_07",
            "FAKE_ENC_TOKEN_07",
        ),
        (
            "https://example.com/org/repo.git#access_token=FAKE_FRAG_TOKEN_08",
            "FAKE_FRAG_TOKEN_08",
        ),
        (
            r"https://CORP\alice:FAKE_DOMAIN_PWD_09@example.com/org/repo.git",
            "FAKE_DOMAIN_PWD_09",
        ),
        (
            r"https://CORP\alice@example.com/org/repo.git",
            r"CORP\alice",
        ),
        (
            r"ssh://CORP\alice:FAKE_SSH_DOMAIN_PWD_10@example.com/org/repo.git",
            "FAKE_SSH_DOMAIN_PWD_10",
        ),
        (
            "ssh://alice%3AFAKE_PCT_PWD_11@example.com/org/repo.git",
            "FAKE_PCT_PWD_11",
        ),
        (
            "alice:FAKE_SCP_PWD_12@github.com:org/repo.git",
            "FAKE_SCP_PWD_12",
        ),
        (
            r"CORP\alice:FAKE_SCP_DOMAIN_PWD_13@github.com:org/repo.git",
            "FAKE_SCP_DOMAIN_PWD_13",
        ),
    ];
    for (url, needle) in secret_cases {
        assert!(
            push_url_contains_embedded_credentials(url),
            "MUST detect embedded credential/sensitive query in '{url}'"
        );
        let err = build_safe_force_push_with_lease_git_args(
            "origin",
            url,
            "main",
            &"a".repeat(40),
            "refs/heads/main",
            &"b".repeat(40),
        )
        .expect_err("build_safe_force_push_with_lease_git_args MUST reject credential URL");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        let serialized = serde_json::to_string(&err).expect("serialize err");
        assert!(
            !serialized.contains(needle),
            "error MUST NOT echo fake secret '{needle}' for '{url}': {serialized}"
        );
    }

    // 2. 正向放行：正常 HTTPS（含无害查询参数）、路径含 `@`、无密码 SSH、无密码 SCP 与本地路径
    for clean_url in [
        "https://example.com/org/repo.git",
        "https://example.com/org/repo.git?ref=main&depth=1",
        "https://example.com/@scope/repo.git",
        "ssh://git@github.com/org/repo.git",
        "git@github.com:org/repo.git",
        "file:///tmp/user@host/bare.git",
        "/tmp/bare.git",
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
            "clean URL '{clean_url}' MUST pass force-push arg builder"
        );
    }

    // 3. 端到端 + 真实 Trace2 临时文件内容断言
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r6p103-d0");
        let fx = DualCloneBareFixture::new("turret-m12-r8-r6p103-fpush");
        let orig_bare_url = fx.origin_push_url(&fx.clone_a);
        let base_oid = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);

        let app_state = d0.create_app_state(fx.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open clone_a");
        let token = handle.session_token();

        let trace_dir = ExclusiveTempDir::new_or_panic("turret-r8-trace2-assert");

        // 3a. 查询串 access_token 与域账号 URL 均在进入 push / Trace2 前拦截，不生成 Trace2 文件
        for (idx, (bad_url, fake_secret)) in [
            (
                "https://example.invalid/org/repo.git?access_token=FAKE_R8_TRACE2_TOKEN",
                "FAKE_R8_TRACE2_TOKEN",
            ),
            (
                r"https://CORP\alice:FAKE_R8_DOMAIN_PASS@example.invalid/org/repo.git",
                "FAKE_R8_DOMAIN_PASS",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", bad_url]);
            let snap = handle.refresh_snapshot(None).await.expect("refresh bad");
            let trace_path = trace_dir.path().join(format!("blocked-{idx}.jsonl"));
            let err = force_push_with_lease_with_hooks(
                &handle,
                &token,
                ForcePushWithLeaseRequest {
                    repo_id: snap.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: bad_url.to_string(),
                    local_branch: "main".to_string(),
                    expected_local_oid: base_oid.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: base_oid.clone(),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: format!("op-r8-r6p103-blocked-{idx}"),
                    expected_state_version: snap.state_version,
                },
                |_frame| {},
                &fx.isolated_git_envs(),
                None,
                ForcePushTestHooks {
                    trace2_capture_path: Some(trace_path.clone()),
                    ..Default::default()
                },
            )
            .await
            .expect_err("Credential-bearing push URL MUST be rejected before Trace2");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
            assert!(
                !trace_path.exists(),
                "Trace2 file MUST NOT be created for rejected credential URL '{bad_url}'"
            );
            let serialized = serde_json::to_string(&err).expect("serialize err");
            assert!(
                !serialized.contains(fake_secret),
                "rejected error MUST NOT leak '{fake_secret}': {serialized}"
            );
        }

        // 3b. 正常无凭据远端强推：实证 Trace2 文件已创建、含真实 push start 事件且全文不含任何假凭据
        fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", &orig_bare_url]);
        fs::write(fx.clone_a.join("app.txt"), b"v2-r8-clean\n").expect("write amended");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: r8 clean amend"]);
        let new_local_oid = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        let snap_ok = handle.refresh_snapshot(None).await.expect("refresh ok");
        let clean_trace_path = trace_dir.path().join("clean-push.jsonl");

        let ok_resp = force_push_with_lease_with_hooks(
            &handle,
            &token,
            ForcePushWithLeaseRequest {
                repo_id: snap_ok.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: orig_bare_url,
                local_branch: "main".to_string(),
                expected_local_oid: new_local_oid.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: base_oid,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r8-r6p103-clean-ok".to_string(),
                expected_state_version: snap_ok.state_version,
            },
            |_frame| {},
            &fx.isolated_git_envs(),
            None,
            ForcePushTestHooks {
                trace2_capture_path: Some(clean_trace_path.clone()),
                ..Default::default()
            },
        )
        .await
        .expect("Clean force-push MUST succeed");
        assert!(!ok_resp.rejected_non_fast_forward);
        assert!(
            clean_trace_path.exists(),
            "Trace2 file MUST be created for executed clean push"
        );
        let trace_text = fs::read_to_string(&clean_trace_path).expect("read trace2 file");
        assert!(
            trace_text.contains("\"event\":\"start\"") || trace_text.contains("\"argv\""),
            "Trace2 file should contain Git startup event: {trace_text}"
        );
        assert!(
            !trace_text.contains("FAKE_R8_TRACE2_TOKEN")
                && !trace_text.contains("FAKE_R8_DOMAIN_PASS")
                && !trace_text.contains("access_token="),
            "Trace2 file MUST NOT contain any credentials: {trace_text}"
        );

        d0.assert_decoy_untouched();
    });
}

/// W3A-R7-P1-01：Revert Abort 写前必须校验 `sequencer/abort-safety` 与当前 HEAD 语义一致，
/// 写后必须对照恢复目标与权威 HEAD；手工提交后选择 Abort 不得误判成功或清空 sequencer。
#[test]
fn r8_p1_01_revert_abort_rejects_abort_safety_mismatch_and_unrewound_head() {
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r7p101-d0");

        // === 子场景 A（报告精确触发场景）：多提交 Revert 冲突 -> 手工 git commit -> 刷新后执行 Abort 必须拦截 ===
        {
            let repo = TempGitRepo::new("turret-m12-r8-r7p101-manual-commit", true);
            repo.write_file("a.txt", b"a0\n");
            repo.write_file("b.txt", b"b0\n");
            repo.git_ok(&["add", "a.txt", "b.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("a.txt", b"a1\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("b.txt", b"b1\n");
            repo.git_ok(&["add", "b.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2 edit b"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a3\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c3 edit a conflict"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            // 启动多提交 Revert：C1 冲突暂停，后续仍有 C2
            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid, &c2_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start multi revert");
            assert!(!rev_out.status.success(), "must pause on C1 conflict");

            // 用户手工解决冲突并执行 `git commit`（移除 REVERT_HEAD，保留 sequencer/*，HEAD 偏离 abort-safety）
            repo.write_file("a.txt", b"a-manual-resolved\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "fix: manual resolve step 1"]);
            let manual_head = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            assert_ne!(manual_head, c3_oid);
            assert!(!repo.path().join(".git").join("REVERT_HEAD").exists());
            assert!(repo.path().join(".git").join("sequencer").join("todo").exists());

            let seq_todo_before =
                fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo");

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (_handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open manual-commit revert repo");
            assert_eq!(snap.operation_kind, RepoOperationKind::Reverting);

            let err = crate::commands::repo_revert_abort_in_state(
                &app_state,
                RevertAbortRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r8-r7p101-abort-safety-mismatch".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
            )
            .await
            .expect_err("Revert Abort MUST reject when HEAD diverged from sequencer/abort-safety");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            let details = err.details.as_ref().expect("abort safety details");
            assert_eq!(details["reason"], "revert_abort_safety_head_mismatch");
            assert_eq!(details["actualHeadOid"], manual_head);
            assert_eq!(details["abortTargetOid"], c3_oid);
            // 写前拦截后，手工提交 HEAD 与 sequencer 状态完整保留
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), manual_head);
            assert_eq!(
                fs::read(repo.path().join(".git").join("sequencer").join("todo"))
                    .expect("todo after"),
                seq_todo_before
            );
        }

        // === 子场景 B（写后权威 HEAD 防线）：主写返回 0 但写后 HEAD 未回到恢复目标时绝不按成功交付 ===
        {
            let repo = TempGitRepo::new("turret-m12-r8-r7p101-post-check", true);
            repo.write_file("a.txt", b"a0\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c0 base"]);

            repo.write_file("a.txt", b"a1\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1 edit a"]);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            repo.write_file("a.txt", b"a2\n");
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2 edit a conflict"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let rev_out = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &["revert", "--no-edit", &c1_oid],
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("start single revert");
            assert!(!rev_out.status.success(), "must pause on conflict");

            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open post-check abort repo");
            let token = handle.session_token();

            let rp = repo.path().to_path_buf();
            let env_clone = repo.env_state.clone();
            let envs_clone = repo.isolated_git_envs();
            let c1_for_hook = c1_oid.clone();
            let err = revert_abort_with_hooks(
                &handle,
                &token,
                RevertAbortRequest {
                    repo_id: snap.repo_id.clone(),
                    operation_id: "op-r8-r7p101-post-unrewound".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: Some(snap.index_version),
                },
                None,
                RevertTestHooks {
                    after_exec_before_post_probe: Some(Box::new(move || {
                        // 模拟写后 HEAD 停留在非预期提交 c1 而非恢复目标 c2
                        let out = build_isolated_test_git_cmd(
                            &env_clone,
                            &rp,
                            &["reset", "--hard", &c1_for_hook],
                            &envs_clone,
                        )
                        .output()
                        .expect("move HEAD away from abort target");
                        assert!(out.status.success());
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("Revert Abort MUST fail when post-write authoritative HEAD != abortTargetOid");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            let details = err.details.as_ref().expect("post details");
            assert_eq!(details["reason"], "revert_abort_did_not_rewind_head");
            assert_eq!(details["expectedAbortTargetOid"], c2_oid);
            assert_eq!(details["actualHeadOid"], c1_oid);
        }

        d0.assert_decoy_untouched();
    });
}

/// W3A-R7-P1-02：`sequencer/todo` 按原始字节解析动作动词与目标提交标识符，
/// 在 `i18n.logOutputEncoding=ISO-8859-1` 生成合法非 UTF-8 主题的真实多提交 Revert 中 Continue 必须正常完成。
#[test]
fn r8_p1_02_revert_continue_accepts_valid_non_utf8_sequencer_todo_subject() {
    // 1. 纯字节解析器正反向断言
    let valid_latin1_todo = b"# comment with latin1 \xe9\nrevert 1111111111111111111111111111111111111111 # fix: caf\xe9 r\xe9sum\xe9\nrevert 2222222222222222222222222222222222222222 # \xfcber\n".to_vec();
    assert!(std::str::from_utf8(&valid_latin1_todo).is_err());
    let parsed = parse_sequencer_todo_revert_specs(&valid_latin1_todo)
        .expect("byte-based todo parser MUST accept non-UTF-8 subject bytes");
    assert_eq!(
        parsed,
        vec![
            "1111111111111111111111111111111111111111".to_string(),
            "2222222222222222222222222222222222222222".to_string(),
        ]
    );
    assert!(parse_sequencer_todo_revert_specs(b"pick 1111111 # nope\n").is_err());
    assert!(parse_sequencer_todo_revert_specs(b"revert -n 1111111 # opt\n").is_err());
    assert!(parse_sequencer_todo_revert_specs(b"revert \xff\xfe # bad oid\n").is_err());

    // 2. 真实 Git 仓库 `i18n.logOutputEncoding=ISO-8859-1` 多提交 Revert Continue 端到端回归
    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r7p102-d0");
        let repo = TempGitRepo::new("turret-m12-r8-r7p102-latin1", true);
        repo.git_ok(&["config", "--local", "i18n.logOutputEncoding", "ISO-8859-1"]);

        repo.write_file("a.txt", b"a0\n");
        repo.write_file("b.txt", b"b0\n");
        repo.git_ok(&["add", "a.txt", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: base"]);

        repo.write_file("a.txt", b"a1\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: caf\u{00e9} step 1"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("b.txt", b"b1\n");
        repo.git_ok(&["add", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: r\u{00e9}sum\u{00e9} \u{00fc}ber step 2"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("a.txt", b"a3\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: conflict on a"]);

        let rev_out = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["revert", "--no-edit", &c1_oid, &c2_oid],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("start multi revert with ISO-8859-1");
        assert!(!rev_out.status.success(), "must pause on C1 conflict");

        let todo_bytes =
            fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("read todo");
        assert!(
            std::str::from_utf8(&todo_bytes).is_err(),
            "Git under i18n.logOutputEncoding=ISO-8859-1 MUST produce non-UTF-8 sequencer/todo bytes"
        );

        repo.write_file("a.txt", b"a-resolved-latin1\n");
        repo.git_ok(&["add", "a.txt"]);

        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (_handle, snap) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open latin1 todo repo");
        assert_eq!(snap.operation_kind, RepoOperationKind::Reverting);

        let ok_resp = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap.repo_id.clone(),
                operation_id: "op-r8-r7p102-latin1-cont-ok".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: Some(snap.index_version),
            },
        )
        .await
        .expect("Revert Continue MUST succeed on valid non-UTF-8 sequencer/todo subject");
        assert!(!ok_resp.has_conflicts);
        assert_eq!(ok_resp.snapshot.operation_kind, RepoOperationKind::None);
        assert_eq!(repo.read_file("a.txt"), b"a-resolved-latin1\n");
        assert_eq!(repo.read_file("b.txt"), b"b0\n");

        d0.assert_decoy_untouched();
    });
}

/// W3A-R7-P1-03：Stash Save 在仓库有效 `core.fileMode=true` 时必须将普通文件所有者可执行位纳入
/// `assume-unchanged` 隐藏修改检测及写前/写后工作树内容证据；`core.fileMode=false` 时不误拦。
#[test]
fn r8_p1_03_stash_save_protects_hidden_executable_bit_and_verifies_mode_evidence() {
    // POSIX 可执行位仅在非 Windows 文件系统生效（零平台 `#[cfg]`；Windows 显式输出平台不适用原因及覆盖范围，禁止静默返回）
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!(
            "[M12-PLATFORM-NOT-APPLICABLE][W3A-R7-P1-03] 当前宿主为 Windows（NTFS 无 POSIX 所有者可执行位 0o755 语义），本用例单列平台不适用；未覆盖范围：assume-unchanged 可执行位隐藏修改拦截与 100755 写后模式证据仅在 POSIX（macOS/Linux）实测，不得据此宣称 Windows 已实测该行为"
        );
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r8-r7p103-d0");
        let repo = TempGitRepo::new("turret-m12-r8-r7p103-exec", true);
        repo.git_ok(&["config", "--local", "core.fileMode", "true"]);
        repo.write_file("run.sh", b"#!/bin/sh\necho hi\n");
        repo.write_file("other.txt", b"v1\n");
        repo.git_ok(&["add", "run.sh", "other.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add non-exec run.sh"]);
        assert!(
            repo.git_stdout(&["ls-files", "--stage", "run.sh"])
                .starts_with("100644 "),
            "run.sh MUST start as 100644"
        );

        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open exec-bit stash repo");
        let token = handle.session_token();

        // 1. 反向（报告精确场景）：`run.sh` 设为 `assume-unchanged` 且仅增加所有者可执行位，`other.txt` 有修改
        repo.git_ok(&["update-index", "--assume-unchanged", "run.sh"]);
        platform::set_file_mode(&repo.path().join("run.sh"), 0o755).expect("chmod +x run.sh");
        repo.write_file("other.txt", b"v2-modified\n");
        let snap_hidden = handle.refresh_snapshot(None).await.expect("refresh hidden");

        let err = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_hidden.repo_id.clone(),
                message: Some("must block hidden exec bit".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r8-r7p103-hidden-exec-blocked".to_string(),
                expected_state_version: snap_hidden.state_version,
                expected_index_version: snap_hidden.index_version,
            },
        )
        .await
        .expect_err("Stash Save MUST reject hidden executable-bit change under core.fileMode=true");
        assert_eq!(err.code, AppErrorCode::RepoConflict);
        let d = err.details.as_ref().expect("hidden exec details");
        assert_eq!(d["reason"], "stash_save_hidden_tracked_changes_blocked");
        assert!(
            d["hiddenPaths"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "run.sh")),
            "hiddenPaths MUST include run.sh: {d:?}"
        );
        // 可执行位与普通修改完整保留，且未创建 Stash
        let run_meta = fs::symlink_metadata(repo.path().join("run.sh")).expect("meta run.sh");
        assert!(
            platform::is_git_executable_mode(&run_meta),
            "run.sh MUST retain executable bit after rejection"
        );
        assert_eq!(repo.read_file("other.txt"), b"v2-modified\n");
        let list_empty = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_hidden.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes");
        assert!(list_empty.stashes.is_empty());

        // 2. 正向对照：`core.fileMode=false` 下仅可执行位变化不误拦 Stash Save
        repo.git_ok(&["config", "--local", "core.fileMode", "false"]);
        let snap_fm_false = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh fileMode=false");
        let ok_fm_false = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_fm_false.repo_id.clone(),
                message: Some("fileMode=false allows exec bit".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r8-r7p103-fm-false-ok".to_string(),
                expected_state_version: snap_fm_false.state_version,
                expected_index_version: snap_fm_false.index_version,
            },
        )
        .await
        .expect("Stash Save under core.fileMode=false MUST succeed");
        assert!(ok_fm_false.created_stash_oid.is_some());

        // 3. 写后工作树模式证据验证：切回 `core.fileMode=true`，取消 `assume-unchanged` 后仅修改 `run.sh` 可执行位 ->
        //    3a) 正常保存成功且 Stash 工作树精确记录 `100755 run.sh`
        repo.git_ok(&["config", "--local", "core.fileMode", "true"]);
        repo.git_ok(&["update-index", "--no-assume-unchanged", "run.sh"]);
        platform::set_file_mode(&repo.path().join("run.sh"), 0o755).expect("chmod +x run.sh again");
        let snap_exec_only = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh exec only");
        let ok_exec_only = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_exec_only.repo_id.clone(),
                message: Some("normal exec-only stash".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r8-r7p103-exec-only-ok".to_string(),
                expected_state_version: snap_exec_only.state_version,
                expected_index_version: snap_exec_only.index_version,
            },
        )
        .await
        .expect("Normal exec-only Stash Save MUST succeed");
        let created_oid = ok_exec_only
            .created_stash_oid
            .clone()
            .expect("created_stash_oid must be confirmed");
        assert!(!ok_exec_only.identity_uncertain);
        assert!(
            repo.git_stdout(&["ls-tree", &created_oid, "run.sh"])
                .starts_with("100755 "),
            "stash worktree MUST record 100755 for run.sh"
        );

        //    3b) 写后工作树模式证据拦截冒充：用 after_push 钩子将刚创建的 `100755` Stash 替换为同内容但 `100644` 的外部 Stash，
        //        写后证据核验必须识破模式不匹配并降级为 `identity_uncertain = true, created_stash_oid = None`
        platform::set_file_mode(&repo.path().join("run.sh"), 0o755).expect("chmod +x run.sh 3b");
        repo.write_file("other.txt", b"v3-same-blob\n");
        let snap_swap = handle.refresh_snapshot(None).await.expect("refresh swap");
        let rp = repo.path().to_path_buf();
        let env_clone = repo.env_state.clone();
        let envs_clone = repo.isolated_git_envs();
        let swap_resp = stash_save_with_hooks(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap_swap.repo_id.clone(),
                message: Some("same-label-mode-mismatch".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r8-r7p103-mode-evidence-swap".to_string(),
                expected_state_version: snap_swap.state_version,
                expected_index_version: snap_swap.index_version,
            },
            None,
            StashSaveTestHooks {
                after_push: Some(Box::new(move || {
                    // 删除刚创建的 100755 Stash，换成相同内容与备注但 run.sh 保持 100644 的外部 Stash
                    let drop_out = build_isolated_test_git_cmd(
                        &env_clone,
                        &rp,
                        &["stash", "drop", "stash@{0}"],
                        &envs_clone,
                    )
                    .output()
                    .expect("drop real stash");
                    assert!(drop_out.status.success());
                    fs::write(rp.join("other.txt"), b"v3-same-blob\n").expect("write other");
                    let push_fake = build_isolated_test_git_cmd(
                        &env_clone,
                        &rp,
                        &["stash", "push", "-m", "same-label-mode-mismatch"],
                        &envs_clone,
                    )
                    .output()
                    .expect("push 100644 decoy stash");
                    assert!(push_fake.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("mode mismatch decoy should degrade gracefully to identity_uncertain");
        assert!(
            swap_resp.identity_uncertain && swap_resp.created_stash_oid.is_none(),
            "post-write worktree mode evidence MUST reject 100644 decoy for expected 100755 stash: {swap_resp:?}"
        );

        d0.assert_decoy_untouched();
    });
}
