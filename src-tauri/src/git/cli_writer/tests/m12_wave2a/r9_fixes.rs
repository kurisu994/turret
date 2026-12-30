//! M1.2 Wave 2A 第 9 轮定点收口修复回归测试：
//! - P1-R8-08：Windows 不支持 ADS 的 FAT32/exFAT 卷错误码 87 按卷能力精确分类（跨平台纯逻辑矩阵）
//! - P0-R8-04：常规实例 Hunk Stage/Unstage 与辅助 status 禁用外部 Hook 与 fsmonitor；D0 绝不采用未验证的 `.turret-d0-disabled-hooks` 哨兵
//! - P0-R8-05：独立隔离实例 Git 隔离环境创建失败时 fail-closed 拒绝且不启动任何 Git 子进程
//! - P1-R8-02：显式 `AppState::with_data_dir` 后再挂载隔离运行时，废纸篓目标与 `RepoManager`/handle 侧严格一致
//! - P1-R8-03：持写期间关闭并重开复用句柄后，旧会话准备凭据立即失效并被 `StaleState` 拒绝
//! - P1-R8-05：恢复权限计算在所有者执行位已符合 Index 时完整保留原权限，不隐式改写组/其他用户执行位
//!
//! 严守 D0 测试隔离红线：全部使用独立临时目录、受控隔离 Git 配置与隔离废纸篓目录，零新增平台 `#[cfg]`。

use super::*;
use crate::git::cli_writer::clone_command::{build_clone_git_command, CloneGitCommandParams};
use crate::git::cli_writer::discard_index::read_discard_authoritative_view_readonly;
use crate::git::cli_writer::sync_command::build_sync_git_command;
use crate::git::cli_writer::write_support::{
    build_readonly_aux_git_command_for_paths, build_write_git_command_with_auth_and_envs,
    resolve_d0_safe_hooks_path,
};
use crate::ipc::{
    AppErrorCode, ApplyHunkRequest, DiffBasis, DiffRequest, DiscardFilesRequest, HunkAction,
    PrepareDiscardFilesRequest, SyncAuthMode,
};
use crate::platform::{AuthMode, ExclusiveTempDir, PlatformTarget, TrashTarget};
use crate::repo_manager::{IsolatedTrashPolicy, RepoManager, WriteContext, WriteOpRequest};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn read_posix_mode_octal(path: &Path) -> u32 {
    let perms = fs::symlink_metadata(path)
        .expect("read file metadata")
        .permissions();
    let mode_text = format!("{perms:?}");
    let idx = mode_text
        .find("mode: 0o")
        .expect("POSIX Permissions Debug format should contain mode: 0o...");
    let rest = &mode_text[idx + "mode: 0o".len()..];
    let digits: String = rest
        .chars()
        .take_while(|ch| matches!(ch, '0'..='7'))
        .collect();
    u32::from_str_radix(&digits, 8).expect("parse octal mode") & 0o777
}

/// P1-R8-08：跨平台纯逻辑矩阵测试 —— `FindFirstStreamW` 错误码 `87`（`ERROR_INVALID_PARAMETER`）仅在明确查得卷不支持
/// `FILE_NAMED_STREAMS`（`Some(false)`）时归类为无命名数据流；卷支持命名流或卷能力未知时仍 fail-closed 报错；
/// 错误码 `1`/`38`/`50` 保持既有空集合语义，其他错误码一律 fail-closed 拒绝。
#[test]
fn m12_r9_p1_08_windows_find_stream_error_87_classification_by_volume_capability() {
    // 1. ERROR_INVALID_PARAMETER (87) 严格依赖卷能力 FILE_NAMED_STREAMS
    assert!(
        platform::is_windows_find_stream_empty_or_unsupported(Some(87), Some(false)),
        "错误码 87 + 卷不支持命名流（FAT32/exFAT）应安全归类为空集合"
    );
    assert!(
        !platform::is_windows_find_stream_empty_or_unsupported(Some(87), Some(true)),
        "错误码 87 + 卷支持命名流（NTFS）必须按真实查询错误 fail-closed 拒绝"
    );
    assert!(
        !platform::is_windows_find_stream_empty_or_unsupported(Some(87), None),
        "错误码 87 + 卷能力无法确认（None）必须按真实查询错误 fail-closed 拒绝"
    );

    // 2. 既有错误码 1 (ERROR_INVALID_FUNCTION) / 38 (ERROR_HANDLE_EOF) / 50 (ERROR_NOT_SUPPORTED) 维持空集合语义
    for code in [1, 38, 50] {
        for cap in [None, Some(false), Some(true)] {
            assert!(
                platform::is_windows_find_stream_empty_or_unsupported(Some(code), cap),
                "既有错误码 {code}（卷能力 {cap:?}）必须保持视为空集合"
            );
        }
    }

    // 3. 其他错误码（如 ERROR_ACCESS_DENIED=5、ERROR_FILE_NOT_FOUND=2、ERROR_SHARING_VIOLATION=32、None）一律 fail-closed
    for code in [None, Some(0), Some(2), Some(5), Some(32), Some(122)] {
        for cap in [None, Some(false), Some(true)] {
            assert!(
                !platform::is_windows_find_stream_empty_or_unsupported(code, cap),
                "错误码 {code:?}（卷能力 {cap:?}）必须按真实错误 fail-closed 拒绝"
            );
        }
    }
}

/// P0-R8-04（第一部分）：常规（非 D0 隔离）实例中，仓库配置外部 `core.hooksPath` 与外部 `core.fsmonitor` 时，
/// Hunk Stage、Hunk Unstage、辅助 `git status`（及权威视图读取）与整文件 Discard 均不得触发外部 Hook 或 fsmonitor；
/// 同时既有 `commit`/`fetch` 命令构造在常规实例下保持原有行为不被全局禁用 Hook。
#[test]
fn m12_r9_p0_04_regular_instance_hunk_stage_unstage_and_aux_status_block_hooks_and_fsmonitor() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX shell 外部 Hook 与 fsmonitor 脚本测试仅在 POSIX 运行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r9-p0-04-regular-inst", true);
        repo.write_file("multi.txt", b"line-1\nline-2\nline-3\nline-4\n");
        repo.write_file("missing.txt", b"base-missing\n");
        repo.git_ok(&["add", "multi.txt", "missing.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed regular instance hook/fsmonitor test"]);

        // 构造外部 Hook 与外部 fsmonitor 脚本（均落在测试隔离临时目录，且若被触发会写出标记文件）
        let ext_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-04-ext-scripts");
        let ext_hooks_dir = ext_dir.path().join("ext-hooks");
        fs::create_dir_all(&ext_hooks_dir).expect("mkdir ext-hooks");
        let hook_marker = ext_dir.path().join("hook-triggered.marker");
        let fsmon_marker = ext_dir.path().join("fsmonitor-triggered.marker");

        for hook_name in ["post-index-change", "post-checkout", "pre-applypatch"] {
            let script = ext_hooks_dir.join(hook_name);
            fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho '{hook_name}' >> '{}'\nexit 0\n",
                    hook_marker.display()
                ),
            )
            .expect("write external hook");
            platform::set_executable_permissions(&script).expect("chmod external hook");
        }
        let fsmon_script = ext_dir.path().join("evil-fsmonitor.sh");
        fs::write(
            &fsmon_script,
            format!(
                "#!/bin/sh\necho 'fsmon' >> '{}'\nprintf '\\0'\nexit 0\n",
                fsmon_marker.display()
            ),
        )
        .expect("write external fsmonitor");
        platform::set_executable_permissions(&fsmon_script).expect("chmod external fsmonitor");

        // 将外部 core.hooksPath 与 core.fsmonitor 写入样仓本地配置
        repo.git_ok(&[
            "config",
            "--local",
            "core.hooksPath",
            &ext_hooks_dir.to_string_lossy(),
        ]);
        repo.git_ok(&[
            "config",
            "--local",
            "core.fsmonitor",
            &fsmon_script.to_string_lossy(),
        ]);

        // 构造常规（非 D0 隔离）RepoManager：env_state 未启用 isolated_mode，同时通过 git_env_overrides 隔离宿主 HOME/gitconfig
        let regular_env = EnvFixState::new();
        assert!(
            !regular_env.is_d0_isolated(),
            "本测试必须验证非 D0 隔离的常规实例路径"
        );
        let manager = RepoManager::new(regular_env.clone());
        manager.set_git_env_overrides(repo.isolated_git_envs());

        repo.write_file("multi.txt", b"line-1\nline-2-edited\nline-3\nline-4\n");
        fs::remove_file(repo.path().join("missing.txt")).expect("remove missing.txt");

        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo with regular manager");

        // 1. Wave 2A 辅助只读权威视图（含 git status / ls-files / diff-files）不得触发外部 Hook 或 fsmonitor
        let regular_runner = ProcessRunner::new(regular_env.clone())
            .with_extra_envs(repo.isolated_git_envs());
        let aux_cmd = build_readonly_aux_git_command_for_paths(
            &regular_runner,
            handle.worktree_root(),
            handle.git_dir(),
            handle.common_dir(),
            &[OsString::from("status"), OsString::from("--porcelain=v1")],
            &repo.isolated_git_envs(),
        )
        .expect("build regular readonly aux cmd");
        let aux_args: Vec<String> = aux_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            aux_args.iter().any(|a| a == "core.fsmonitor=false"),
            "常规实例辅助只读命令必须显式设置 core.fsmonitor=false, args={aux_args:?}"
        );
        assert!(
            aux_args.iter().any(|a| a.starts_with("core.hooksPath=")),
            "常规实例辅助只读命令必须显式设置隔离空 core.hooksPath, args={aux_args:?}"
        );
        let _view = read_discard_authoritative_view_readonly(
            &regular_runner,
            handle.worktree_root(),
            handle.git_dir(),
            handle.common_dir(),
            &repo.isolated_git_envs(),
            None,
            "op-r9-aux-view",
        )
        .await
        .expect("read authoritative view on regular instance");
        assert!(!hook_marker.exists(), "辅助只读命令不得触发外部 Hook");
        assert!(!fsmon_marker.exists(), "辅助只读命令不得触发外部 fsmonitor");

        // 2. 常规实例 Hunk Stage（git apply --cached）不得触发外部 post-index-change 或 fsmonitor
        let diff_unstaged = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "multi.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: Some("r9-regular-diff-unstaged".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &regular_env,
        )
        .await
        .expect("read unstaged diff");
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "multi.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_unstaged.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r9-regular-stage".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("regular instance hunk stage must succeed");
        assert!(!hook_marker.exists(), "常规实例 Hunk Stage 不得触发外部 Hook");
        assert!(!fsmon_marker.exists(), "常规实例 Hunk Stage 不得触发外部 fsmonitor");

        // 3. 常规实例 Hunk Unstage（git apply --cached --reverse）不得触发外部 Hook 或 fsmonitor
        let diff_staged = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "multi.txt".to_string(),
                basis: DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: Some("r9-regular-diff-staged".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &regular_env,
        )
        .await
        .expect("read staged diff");
        let snap2 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "multi.txt".to_string(),
                basis: DiffBasis::Staged,
                action: HunkAction::Unstage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_staged.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r9-regular-unstage".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("regular instance hunk unstage must succeed");
        assert!(!hook_marker.exists(), "常规实例 Hunk Unstage 不得触发外部 Hook");
        assert!(!fsmon_marker.exists(), "常规实例 Hunk Unstage 不得触发外部 fsmonitor");

        // 4. 常规实例整文件 Discard（含 Missing 走 git restore --worktree 分支）不得触发外部 Hook 或 fsmonitor
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-04-trash");
        let prep = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["multi.txt".to_string(), "missing.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare discard on regular instance");
        let _discard_resp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["multi.txt".to_string(), "missing.txt".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-r9-regular-discard".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("discard on regular instance must succeed");
        assert!(
            !hook_marker.exists(),
            "常规实例整文件 Discard（含 Missing restore 分支）不得触发外部 Hook"
        );
        assert!(
            !fsmon_marker.exists(),
            "常规实例整文件 Discard 不得触发外部 fsmonitor"
        );

        // 5. 回归保护：常规非隔离实例下既有 commit / fetch 命令不被全局禁用 core.hooksPath / core.fsmonitor
        let ctx = WriteContext {
            repo_id: handle.repo_id().to_string(),
            operation_id: "op-r9-check-preserved".to_string(),
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: handle.is_linked_worktree(),
            env_state: regular_env.clone(),
            git_env_overrides: repo.isolated_git_envs(),
            cancel: None,
            base_state_version: snap2.state_version,
            base_index_version: snap2.index_version,
        };
        let commit_cmd = build_write_git_command_with_auth_and_envs(
            &regular_runner,
            &ctx,
            &[OsString::from("commit"), OsString::from("-m"), OsString::from("test")],
            true,
            AuthMode::ForegroundInteractive,
            &repo.isolated_git_envs(),
        )
        .expect("build regular commit cmd");
        let commit_args: Vec<String> = commit_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            !commit_args.iter().any(|a| a.starts_with("core.hooksPath=")),
            "常规实例 commit 命令不得被全局强加 core.hooksPath, args={commit_args:?}"
        );
        let fetch_cmd = build_sync_git_command(
            &regular_runner,
            &ctx,
            &[OsString::from("fetch")],
            SyncAuthMode::ForegroundInteractive,
            true,
            &repo.isolated_git_envs(),
        )
        .expect("build regular fetch cmd");
        let fetch_args: Vec<String> = fetch_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            !fetch_args.iter().any(|a| a.starts_with("core.hooksPath=")),
            "常规实例 fetch 命令不得被全局强加 core.hooksPath, args={fetch_args:?}"
        );
    });
}

/// P0-R8-04（第二部分）+ P2-R9-02：预置 `.turret-d0-disabled-hooks` 为符号链接、含可执行恶意 Hook 的非空目录或普通文件时，
/// `resolve_d0_safe_hooks_path`、`state/process`、`reader/commands` 与 `clone_command` 绝不采用该哨兵路径，
/// 一律改用经独占创建并实时验证为空的隔离空目录；在 POSIX 下先以正向对照证明 Hook 标记机制有效，再真实执行 Git 写入与克隆操作验证 Hook 未被触发。
#[test]
fn m12_r9_p0_04_d0_hooks_path_never_uses_unverified_sentinel_symlink_or_nonempty_dir() {
    let probe_tmp = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-04-verify-dir");
    // 1. 直接单测 platform::verify_empty_hooks_dir_safe
    let valid_empty = probe_tmp.path().join("valid-empty");
    fs::create_dir(&valid_empty).expect("mkdir valid-empty");
    assert!(
        platform::verify_empty_hooks_dir_safe(&valid_empty).is_ok(),
        "真实空目录应通过 verify_empty_hooks_dir_safe"
    );
    let non_empty = probe_tmp.path().join("non-empty");
    fs::create_dir(&non_empty).expect("mkdir non-empty");
    fs::write(non_empty.join("post-index-change"), b"#!/bin/sh\n").expect("write hook file");
    assert!(
        platform::verify_empty_hooks_dir_safe(&non_empty).is_err(),
        "非空目录必须被 verify_empty_hooks_dir_safe 拒绝"
    );
    let plain_file = probe_tmp.path().join("plain-file");
    fs::write(&plain_file, b"not-a-dir").expect("write plain file");
    assert!(
        platform::verify_empty_hooks_dir_safe(&plain_file).is_err(),
        "普通文件必须被 verify_empty_hooks_dir_safe 拒绝"
    );
    let link_dir = probe_tmp.path().join("link-dir");
    if try_create_test_dir_symlink(&valid_empty, &link_dir, "r9-p0-04-link-empty-dir") {
        assert!(
            platform::verify_empty_hooks_dir_safe(&link_dir).is_err(),
            "符号链接目录必须被 verify_empty_hooks_dir_safe 拒绝"
        );
    }

    // 2. 在真实仓库中预置恶意的 `.git/.turret-d0-disabled-hooks`（分别测含可执行 Hook 的非空目录与符号链接），
    //    先正向对照确认 Hook 触发链路生效，再通过真实 Git 执行验证安全路径绝不触发哨兵/外部 Hook。
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r9-p0-04-sentinel-poison", true);
        repo.write_file("a.txt", b"hello\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed sentinel poison test"]);

        let common_dir = repo.path().join(".git");
        let default_hooks = common_dir.join("hooks");
        if default_hooks.exists() {
            fs::remove_dir_all(&default_hooks).expect("remove default .git/hooks");
        }
        let ext_trap = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-04-ext-trap");
        let trap_marker = ext_trap.path().join("sentinel-hook-fired.marker");
        let ext_evil_hooks = ext_trap.path().join("evil-hooks");
        fs::create_dir_all(&ext_evil_hooks).expect("mkdir evil-hooks");
        for hook_name in ["post-index-change", "post-checkout"] {
            let script = ext_evil_hooks.join(hook_name);
            fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho '{hook_name}' >> '{}'\nexit 0\n",
                    trap_marker.display()
                ),
            )
            .expect("write evil hook");
            platform::set_executable_permissions(&script).expect("chmod evil hook");
        }

        // 场景 A：.git/hooks 不存在 + .git/.turret-d0-disabled-hooks 预先为含可执行 Hook 的非空目录
        let sentinel_path = common_dir.join(".turret-d0-disabled-hooks");
        fs::create_dir_all(&sentinel_path).expect("mkdir poisoned sentinel");
        let sentinel_hook = sentinel_path.join("post-index-change");
        fs::write(
            &sentinel_hook,
            format!(
                "#!/bin/sh\necho 'sentinel-post-index' >> '{}'\nexit 0\n",
                trap_marker.display()
            ),
        )
        .expect("write poisoned sentinel hook");
        platform::set_executable_permissions(&sentinel_hook).expect("chmod poisoned sentinel hook");

        // 正向对照（POSIX）：显式使用该非空哨兵目录执行真实 git add，证明 post-index-change 确会触发并写出标记
        let is_posix = platform::current_platform() != PlatformTarget::Windows;
        if is_posix {
            repo.write_file("pos_sentinel.txt", b"positive-control-a\n");
            let hooks_cfg = format!("core.hooksPath={}", sentinel_path.display());
            repo.git_ok(&["-c", &hooks_cfg, "add", "pos_sentinel.txt"]);
            assert!(
                trap_marker.exists(),
                "正向对照失败：非空哨兵目录中的可执行 post-index-change Hook 必须真实触发标记"
            );
            fs::remove_file(&trap_marker).expect("clear positive control marker A");
            repo.git_ok(&["reset", "--", "pos_sentinel.txt"]);
            fs::remove_file(repo.path().join("pos_sentinel.txt")).expect("remove pos_sentinel.txt");
        }

        let resolved_a = resolve_d0_safe_hooks_path(&common_dir).expect("resolve hooks path A");
        let resolved_a_path = PathBuf::from(&resolved_a);
        assert_ne!(
            resolved_a_path, sentinel_path,
            "resolve_d0_safe_hooks_path 绝不得采用含 Hook 的 .turret-d0-disabled-hooks"
        );
        assert!(
            resolved_a_path.is_absolute(),
            "resolve_d0_safe_hooks_path 返回路径必须是绝对规范路径: {}",
            resolved_a_path.display()
        );
        assert!(
            platform::verify_empty_hooks_dir_safe(&resolved_a_path).is_ok(),
            "返回的 hooksPath 必须是经核验为空的安全目录: {}",
            resolved_a_path.display()
        );

        // 真实执行 D0 隔离写操作（stage_paths 真实修改 Index），验证场景 A 下哨兵目录中的 Hook 未被触发
        repo.write_file("safe_a.txt", b"stage-under-d0-a\n");
        let data_dir_a = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-04-d0-data-a");
        let mgr_a = repo.new_isolated_manager(data_dir_a.path());
        let (handle_a, snap_a) = mgr_a
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo in D0 manager A");
        let _snap_a_after = crate::git::cli_writer::stage_paths(
            &handle_a,
            crate::ipc::StagePathsRequest {
                repo_id: snap_a.repo_id.clone(),
                paths: vec!["safe_a.txt".to_string()],
                operation_id: "op-r10-d0-sentinel-a".to_string(),
                expected_state_version: snap_a.state_version,
                expected_index_version: snap_a.index_version,
            },
            None,
        )
        .await
        .expect("D0 stage_paths must succeed in scenario A");
        assert!(
            !trap_marker.exists(),
            "场景 A：D0 安全路径真实执行 stage_paths 后，非空哨兵目录 Hook 绝不得被触发"
        );
        let _ = mgr_a.close_repo(&snap_a.repo_id);

        // 场景 B：.git/hooks 为指向外部目录的符号链接 + .git/.turret-d0-disabled-hooks 预先为符号链接
        fs::remove_dir_all(&sentinel_path).expect("cleanup sentinel dir");
        if try_create_test_dir_symlink(&ext_evil_hooks, &default_hooks, "r9-default-hooks-symlink")
            && try_create_test_dir_symlink(&ext_evil_hooks, &sentinel_path, "r9-sentinel-symlink")
        {
            if is_posix {
                // 正向对照 1：显式指向符号链接目标执行真实 git add，证明 post-index-change 触发
                repo.write_file("pos_sym.txt", b"positive-control-b\n");
                let hooks_cfg = format!("core.hooksPath={}", ext_evil_hooks.display());
                repo.git_ok(&["-c", &hooks_cfg, "add", "pos_sym.txt"]);
                assert!(
                    trap_marker.exists(),
                    "正向对照失败：符号链接目标中的 post-index-change Hook 必须真实触发"
                );
                fs::remove_file(&trap_marker).expect("clear positive control marker B1");

                // 正向对照 2：显式指向符号链接目标执行真实 git clone，证明 post-checkout 在克隆时真实触发
                let pos_clone_root =
                    ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-04-pos-clone");
                let pos_clone_dst = pos_clone_root.path().join("cloned");
                let pos_clone_dst_str = pos_clone_dst.to_string_lossy().into_owned();
                let src_repo_str = repo.path().to_string_lossy().into_owned();
                repo.git_ok(&["-c", &hooks_cfg, "clone", &src_repo_str, &pos_clone_dst_str]);
                assert!(
                    trap_marker.exists(),
                    "正向对照失败：符号链接目标中的 post-checkout Hook 必须在克隆时真实触发"
                );
                fs::remove_file(&trap_marker).expect("clear positive control marker B2");
            }

            let resolved_b = resolve_d0_safe_hooks_path(&common_dir).expect("resolve hooks path B");
            let resolved_b_path = PathBuf::from(&resolved_b);
            assert_ne!(
                resolved_b_path, sentinel_path,
                "resolve_d0_safe_hooks_path 绝不得采用符号链接 .turret-d0-disabled-hooks"
            );
            assert_ne!(
                resolved_b_path, default_hooks,
                "resolve_d0_safe_hooks_path 绝不得采用符号链接 .git/hooks"
            );
            assert!(
                platform::verify_empty_hooks_dir_safe(&resolved_b_path).is_ok(),
                "返回的 hooksPath 必须是经核验为空的安全目录"
            );

            // 真实执行 D0 隔离写操作（stage_paths），验证符号链接哨兵与 .git/hooks 均未触发
            repo.write_file("safe_b.txt", b"stage-under-d0-b\n");
            let data_dir_b = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-04-d0-data-b");
            let mgr_b = repo.new_isolated_manager(data_dir_b.path());
            let (handle_b, snap_b) = mgr_b
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo in D0 manager B");
            let _snap_b_after = crate::git::cli_writer::stage_paths(
                &handle_b,
                crate::ipc::StagePathsRequest {
                    repo_id: snap_b.repo_id.clone(),
                    paths: vec!["safe_b.txt".to_string()],
                    operation_id: "op-r10-d0-sentinel-b".to_string(),
                    expected_state_version: snap_b.state_version,
                    expected_index_version: snap_b.index_version,
                },
                None,
            )
            .await
            .expect("D0 stage_paths must succeed in scenario B");
            assert!(
                !trap_marker.exists(),
                "场景 B：D0 安全路径真实执行 stage_paths 后，符号链接 Hook 绝不得被触发"
            );

            // 校验 clone_command 在 D0 模式下不采用 staging_dir/.turret-d0-disabled-hooks，并真实执行克隆命令验证 post-checkout 未触发
            let staging_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-04-clone-staging");
            let clone_sentinel = staging_dir.path().join(".turret-d0-disabled-hooks");
            let _ = try_create_test_dir_symlink(
                &ext_evil_hooks,
                &clone_sentinel,
                "r9-clone-sentinel-symlink",
            );
            let d0_env = EnvFixState::new();
            d0_env.configure_isolation(repo.isolated_git_envs());
            let d0_runner = ProcessRunner::new(d0_env);
            let clone_work_dir = staging_dir.path().join("work");
            let remote_src = repo.path().to_string_lossy().into_owned();
            let clone_cmd = build_clone_git_command(
                &d0_runner,
                &CloneGitCommandParams {
                    remote_url: &remote_src,
                    branch: None,
                    auth_mode: SyncAuthMode::NonInteractive,
                    staging_dir: staging_dir.path(),
                    clone_work_dir: &clone_work_dir,
                    extra_clone_args: &[],
                    extra_envs: &[],
                },
            )
            .expect("build d0 clone cmd");
            let clone_hooks_arg = clone_cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .find(|a| a.starts_with("core.hooksPath="))
                .expect("D0 clone cmd must specify core.hooksPath");
            assert!(
                !clone_hooks_arg.contains(".turret-d0-disabled-hooks"),
                "D0 clone cmd 不得使用未验证的 .turret-d0-disabled-hooks, got={clone_hooks_arg}"
            );
            let clone_hooks_path = PathBuf::from(
                clone_hooks_arg
                    .strip_prefix("core.hooksPath=")
                    .expect("strip prefix"),
            );
            assert!(
                clone_hooks_path.is_absolute()
                    && platform::verify_empty_hooks_dir_safe(&clone_hooks_path).is_ok(),
                "D0 clone cmd 的 core.hooksPath 必须为绝对路径并通过安全空目录验证"
            );

            // 真实执行该 D0 clone 命令，证明克隆成功且未触发任何外部/哨兵 Hook
            let clone_out = d0_runner
                .run_command(clone_cmd, None, Some(WRITE_GIT_TIMEOUT))
                .await
                .expect("run d0 clone cmd");
            assert!(
                clone_out.success && clone_work_dir.join(".git").is_dir(),
                "D0 clone 命令应真实克隆成功，stderr={}",
                clone_out.stderr_lossy()
            );
        }

        assert!(
            !trap_marker.exists(),
            "预置在 .turret-d0-disabled-hooks 或外部链接的 Hook 绝不得被执行"
        );
    });
}

/// P0-R8-05 + P2-R9-02：独立隔离实例在隔离 Git 环境创建失败（或仅配置空覆盖）时必须 fail-closed 持久报错，
/// 在任何 Git 探测/子进程启动前直接拒绝，绝不启动 Git 子进程（复用跨平台原生编译 Git spy + 正向对照证明标记机制有效）；
/// 若传入的 `EnvFixState` 已具备完整隔离覆盖则继续沿用，且非隔离 `RepoManager::new` 不受影响。
#[test]
fn m12_r9_p0_05_isolated_git_env_init_failure_fails_closed_without_spawning_git() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r9-p0-05-repo", true);
        repo.write_file("hello.txt", b"hello\n");
        repo.git_ok(&["add", "hello.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed p0-r8-05"]);

        // 复用项目既有跨平台原生编译 Git spy（POSIX 与 Windows 均为真正可执行二进制），绝不在 Windows 写伪 bat 为 git.exe
        let spy_root = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-05-native-git-spy");
        let spy_bin_dir = spy_root.path().join("bin");
        fs::create_dir_all(&spy_bin_dir).expect("mkdir spy bin dir");
        let spy_log_path = spy_root.path().join("git-spy.jsonl");
        fs::write(&spy_log_path, b"").expect("init empty spy log");

        let real_git = repo.env_state.resolve_git_program(None);
        let git_prog = platform::default_git_program(platform::current_platform());
        let spy_exe = spy_bin_dir.join(git_prog);
        fs::write(&spy_exe, build_cross_platform_git_spy_binary_bytes())
            .expect("write native cross-platform git spy binary");
        if platform::current_platform() != PlatformTarget::Windows {
            platform::set_executable_permissions(&spy_exe).expect("chmod native git spy binary");
        }
        fs::write(
            spy_bin_dir.join("git_spy.cfg"),
            format!("{real_git}\n{}\n", spy_log_path.display()),
        )
        .expect("write git_spy.cfg");

        let read_spy_lines = || -> Vec<String> {
            fs::read_to_string(&spy_log_path)
                .expect("read spy log")
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(ToString::to_string)
                .collect()
        };

        // 0. 正向对照：先通过正常 EnvFixState 启动一次 `git --version`，证明跨平台原生 Git spy 标记机制真实有效
        let positive_env = EnvFixState::with_prepended_path_for_test(spy_bin_dir.clone());
        assert_eq!(
            Path::new(&positive_env.resolve_git_program(None)),
            spy_exe.as_path(),
            "spy EnvFixState 必须优先解析到原生 Git spy 二进制"
        );
        let positive_runner =
            ProcessRunner::new(positive_env).with_extra_envs(repo.isolated_git_envs());
        let positive_cmd = positive_runner.build_git_std_command(
            None,
            &[std::ffi::OsStr::new("--version")],
            Some(repo.path()),
            AuthMode::BackgroundNonInteractive,
            platform::PathResolutionMode::BuiltinFastPaths,
        );
        let positive_out = positive_runner
            .run_command(positive_cmd, None, Some(WRITE_GIT_TIMEOUT))
            .await
            .expect("positive control git --version must succeed");
        assert!(positive_out.success, "正向对照 git --version 必须返回成功");
        assert!(
            !read_spy_lines().is_empty(),
            "正向对照失败：正常执行 Git 时原生 Git spy 必须写入至少一条调用记录"
        );
        // 清空正向对照日志，进入 fail-closed 未启动断言阶段
        fs::write(&spy_log_path, b"").expect("clear spy log after positive control");

        // 1. 注入隔离临时目录创建失败
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-05-data");
        let failing_env = EnvFixState::with_prepended_path_for_test(spy_bin_dir.clone());
        let failing_manager = RepoManager::with_env_and_data_dir_with_iso_factory_for_test(
            failing_env.clone(),
            data_dir.path(),
            |_prefix| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected isolated git temp dir failure",
                ))
            },
        );
        assert!(
            failing_manager.env_state().is_d0_isolated(),
            "隔离初始化失败的实例仍须处于 D0 隔离标记下"
        );
        assert!(
            failing_manager.env_state().isolation_init_error().is_some(),
            "隔离初始化失败诊断必须持久记录在 EnvFixState 上"
        );

        // 1a. open_repo_handle 必须在首次 Git 探测前直接 fail-closed 报错
        let open_err = failing_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect_err("隔离环境初始化失败时 open_repo_handle 必须拒绝");
        assert_eq!(open_err.code, AppErrorCode::IoError);

        // 1b. state 探针直接 fail-closed 报错
        let probe_err = crate::git::state::probe_repo_state_with_env(
            repo.path(),
            failing_manager.env_state(),
        )
        .expect_err("隔离环境初始化失败时 probe_repo_state 必须拒绝");
        assert_eq!(probe_err.code, AppErrorCode::IoError);

        // 1c. ProcessRunner::run_command 与 build_tokio_command 均必须 fail-closed 报错
        let runner = ProcessRunner::new(failing_manager.env_state().clone());
        let spec = runner.build_git_spec(
            None,
            &["--version"],
            Some(repo.path()),
            AuthMode::BackgroundNonInteractive,
            platform::PathResolutionMode::BuiltinFastPaths,
        );
        assert!(
            runner.build_tokio_command(&spec).is_err(),
            "build_tokio_command 不得忽略隔离失败错误"
        );
        let cmd = runner.build_git_std_command(
            None,
            &[std::ffi::OsStr::new("--version")],
            Some(repo.path()),
            AuthMode::BackgroundNonInteractive,
            platform::PathResolutionMode::BuiltinFastPaths,
        );
        let run_err = runner
            .run_command(cmd, None, None)
            .await
            .expect_err("ProcessRunner::run_command 必须拦截隔离初始化失败的实例");
        assert_eq!(run_err.code, AppErrorCode::IoError);

        // 核心断言：上述所有路径均未启动任何 Git 子进程！
        assert!(
            read_spy_lines().is_empty(),
            "隔离环境创建失败的实例绝不得启动任何 Git 子进程，实际日志={:?}",
            read_spy_lines()
        );

        // 2. 空覆盖冒充已隔离（仅调用 configure_isolation(Vec::new())）同样必须 fail-closed 且不启动 Git
        let empty_iso_env = EnvFixState::with_prepended_path_for_test(spy_bin_dir);
        empty_iso_env.configure_isolation(Vec::new());
        let empty_runner = ProcessRunner::new(empty_iso_env.clone());
        let empty_cmd = empty_runner.build_git_std_command(
            None,
            &[std::ffi::OsStr::new("--version")],
            Some(repo.path()),
            AuthMode::BackgroundNonInteractive,
            platform::PathResolutionMode::BuiltinFastPaths,
        );
        assert!(
            empty_runner.run_command(empty_cmd, None, None).await.is_err(),
            "空覆盖不得冒充已建立 D0 隔离放行 Git 子进程"
        );
        assert!(
            read_spy_lines().is_empty(),
            "空覆盖隔离态绝不得启动任何 Git 子进程，实际日志={:?}",
            read_spy_lines()
        );

        // 3. 传入已具备完整隔离覆盖的 EnvFixState 时，即使临时目录工厂报错也继续安全沿用该完整覆盖
        let pre_iso_env = EnvFixState::new();
        pre_iso_env.configure_isolation(repo.isolated_git_envs());
        let pre_iso_data = ExclusiveTempDir::new_or_panic("turret-m12-r9-p0-05-pre-iso-data");
        let pre_iso_manager = RepoManager::with_env_and_data_dir_with_iso_factory_for_test(
            pre_iso_env,
            pre_iso_data.path(),
            |_prefix| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "factory should not be required when env_state already has complete isolation",
                ))
            },
        );
        assert!(pre_iso_manager.env_state().isolation_init_error().is_none());
        let (_h, snap) = pre_iso_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("已有完整隔离覆盖的实例必须正常打开仓库");
        assert!(!snap.repo_id.is_empty());
    });
}

/// P1-R8-02：先经 `AppState::with_data_dir(iso.app_data_dir)` 构造实例（原缓存 `<root>/app-data/trash`），
/// 再调用 `mount_isolated_runtime_to_services` 挂载 `<root>/trash` 后：
/// `AppState::resolve_trash_target()`、`RepoManager::isolated_trash_policy()` 与 handle 侧默认 Discard 路由
/// 必须严格一致指向 `<root>/trash`；挂载非法废纸篓失败后一律 fail-closed。
#[test]
fn m12_r9_p1_02_app_state_with_data_dir_then_mount_isolated_routes_same_trash_dir() {
    let rt = build_test_rt();
    rt.block_on(async {
        let iso_root = ExclusiveTempDir::new_or_panic("turret-m12-r9-p1-02-iso-root");
        let iso = crate::desktop::prepare_isolated_runtime_from_value(Some(
            iso_root.path().as_os_str(),
        ))
        .expect("prepare isolated runtime")
        .expect("isolated runtime config");

        // 1. 先显式通过 AppState::with_data_dir(iso.app_data_dir) 创建实例（此时缓存 <root>/app-data/trash）
        let state = crate::desktop::AppState::with_data_dir(&iso.app_data_dir);
        let before_target = state
            .resolve_trash_target()
            .expect("resolve before mount");
        let TrashTarget::IsolatedDir(before_dir) = before_target else {
            panic!("AppState::with_data_dir 绝不得回落真实系统废纸篓");
        };
        assert_eq!(
            fs::canonicalize(&before_dir).expect("canon before"),
            fs::canonicalize(iso.app_data_dir.join("trash")).expect("canon app-data/trash"),
            "挂载前应位于 <root>/app-data/trash"
        );

        // 2. 再调用 mount_isolated_runtime_to_services 挂载 <root>/trash
        let keychain = crate::ai::keychain::KeychainManager::new_default();
        crate::desktop::mount_isolated_runtime_to_services(
            &iso,
            &state.env_fix,
            &state.repo_manager,
            &state.watcher_registry,
            &keychain,
        )
        .expect("mount_isolated_runtime_to_services must succeed");

        // 3. 断言 AppState::resolve_trash_target 与 RepoManager 策略严格一致指向 <root>/trash
        let expected_trash = fs::canonicalize(&iso.trash_dir).expect("canon iso.trash_dir");
        let after_target = state
            .resolve_trash_target()
            .expect("resolve after mount");
        let TrashTarget::IsolatedDir(after_dir) = after_target else {
            panic!("挂载后绝不得回落真实系统废纸篓");
        };
        let canon_after = fs::canonicalize(&after_dir).expect("canon after");
        assert_eq!(
            canon_after, expected_trash,
            "挂载后 AppState::resolve_trash_target 必须更新为 <root>/trash，不得滞留 <root>/app-data/trash"
        );
        match state.repo_manager.isolated_trash_policy() {
            IsolatedTrashPolicy::IsolatedDir(mgr_dir) => {
                assert_eq!(
                    fs::canonicalize(&mgr_dir).expect("canon mgr_dir"),
                    expected_trash,
                    "RepoManager 冻结隔离废纸篓目录必须与 AppState 完全一致"
                );
            }
            other => panic!("期望 IsolatedDir，实际 {other:?}"),
        }

        // 4. 在独立临时仓实际验证：AppState 侧 repo_discard_files_in_state 与 handle 侧默认 discard_files 均路由到 <root>/trash
        let repo = TempGitRepo::new("turret-m12-r9-p1-02-repo", true);
        repo.write_file("base.txt", b"base\n");
        repo.git_ok(&["add", "base.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed trash routing repo"]);
        repo.write_file("via_state.txt", b"state-payload\n");
        repo.write_file("via_handle.txt", b"handle-payload\n");

        let snap = state
            .open_repo(repo.path())
            .await
            .expect("open repo in state");
        let handle = state
            .repo_manager
            .get_handle(&snap.repo_id)
            .expect("get repo handle");

        let prep1 = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["via_state.txt".to_string()],
            },
        )
        .await
        .expect("prepare via_state.txt");
        let resp1 = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["via_state.txt".to_string()],
                expected_targets: prep1.expected_targets,
                operation_id: "op-r9-p1-02-state".to_string(),
                expected_state_version: prep1.state_version,
                expected_index_version: prep1.index_version,
            },
        )
        .await
        .expect("discard via_state.txt via AppState");
        let state_trashed = PathBuf::from(
            resp1.results[0]
                .trashed_path
                .as_deref()
                .expect("trashed_path for via_state.txt"),
        );
        assert!(
            fs::canonicalize(&state_trashed)
                .expect("canon state_trashed")
                .starts_with(&expected_trash),
            "AppState 侧 Discard 必须投递到 <root>/trash，实际={}",
            state_trashed.display()
        );

        let prep2 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["via_handle.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare via_handle.txt");
        let resp2 = discard_files(
            &handle,
            DiscardFilesRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["via_handle.txt".to_string()],
                expected_targets: prep2.expected_targets,
                operation_id: "op-r9-p1-02-handle".to_string(),
                expected_state_version: prep2.state_version,
                expected_index_version: prep2.index_version,
            },
            None,
        )
        .await
        .expect("discard via_handle.txt via handle default route");
        let handle_trashed = PathBuf::from(
            resp2.results[0]
                .trashed_path
                .as_deref()
                .expect("trashed_path for via_handle.txt"),
        );
        assert!(
            fs::canonicalize(&handle_trashed)
                .expect("canon handle_trashed")
                .starts_with(&expected_trash),
            "handle 侧默认 Discard 必须投递到同一 <root>/trash，实际={}",
            handle_trashed.display()
        );

        // 5. 挂载失败（FreezeFailed）后 AppState::resolve_trash_target 必须 fail-closed
        let bad_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p1-02-bad");
        let bad_state = crate::desktop::AppState::with_data_dir(bad_dir.path());
        let bad_trash_file = bad_dir.path().join("not-a-dir-trash");
        fs::write(&bad_trash_file, b"file").expect("write file");
        assert!(
            bad_state
                .repo_manager
                .mount_isolated_trash_dir(&bad_trash_file)
                .is_err(),
            "挂载普通文件作为废纸篓目录必须失败"
        );
        assert!(
            bad_state.resolve_trash_target().is_err(),
            "RepoManager 冻结失败后 AppState::resolve_trash_target 必须 fail-closed"
        );
    });
}

/// P1-R8-03 + P2-R9-01：预览 → 经 `post_sync_scan_hook` 在进入写代际前暂停（绝不触发强制重扫清表或推进版本号）→
/// 持写期间关仓并重开复用同一 `RepoHandle`（断言重开前后磁盘基线及 `state_version` / `index_version` 完全相同）→
/// 新会话提交旧会话 `preparationToken` 必须独立由关仓/重开清表与 `session_generation` 校验拒绝为 `StaleState`；
/// 同一新会话内正常 prepare → discard 仍成功。
#[test]
fn m12_r9_p1_03_close_and_reopen_during_active_write_invalidates_old_prepare_token() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r9-p1-03-reopen-token", true);
        repo.write_file("target.txt", b"base-content\n");
        repo.git_ok(&["add", "target.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed reopen token test"]);
        repo.write_file("target.txt", b"dirty-worktree-edit\n");
        // 创建空 `.git/reftable` 目录以促使写前快速 HEAD 探测回退进入 `sync_disk_state_before_write`（触发 `post_sync_scan_hook`），
        // 同时保持真实 HEAD、Index 与工作区文件基线 100% 不变，避免产生强制重扫或版本号推进的混杂因素。
        fs::create_dir_all(repo.path().join(".git").join("reftable"))
            .expect("create .git/reftable to exercise post_sync_scan_hook cleanly");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p1-03-data");
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p1-03-trash");
        let manager = Arc::new(repo.new_isolated_manager(data_dir.path()));

        // 1. 会话 1 打开仓库并完成 Discard 预览，采集重开前磁盘基线与版本号
        let (handle_s1, snap_s1) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo session 1");
        let gen1 = handle_s1.session_generation();
        let before_versions = handle_s1.current_versions();
        let before_head_oid = snap_s1.head_oid.clone();
        let before_index_fp = reader::compute_index_fingerprint(handle_s1.git_dir())
            .expect("compute index fingerprint before reopen");
        let before_target_bytes = repo.read_file("target.txt");

        let prep_s1 = prepare_discard_files(
            &handle_s1,
            PrepareDiscardFilesRequest {
                repo_id: snap_s1.repo_id.clone(),
                paths: vec!["target.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare discard in session 1");
        assert!(!prep_s1.expected_targets[0].preparation_token.is_empty());
        assert_eq!(
            (prep_s1.state_version, prep_s1.index_version),
            before_versions
        );

        // 2. 启动后台写操作并在进入写代际之前的 `post_sync_scan_hook` 处暂停（不进入 write_op、不触发写后强制重扫）
        let (hook_entered_tx, hook_entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (hook_release_tx, hook_release_rx) = std::sync::mpsc::channel::<()>();
        let write_op_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let write_op_ran_clone = Arc::clone(&write_op_ran);
        let handle_for_bg = Arc::clone(&handle_s1);
        let session_s1_token = handle_s1.session_token();
        let bg_write = tokio::spawn(async move {
            let req = WriteOpRequest::new("op-r9-p1-03-post-sync-pause").with_expected_versions(
                Some(prep_s1.state_version),
                Some(prep_s1.index_version),
            );
            handle_for_bg
                .execute_write_for_session_with_post_sync_scan_hook_for_test(
                    req,
                    &session_s1_token,
                    None,
                    move |_ctx| async move {
                        write_op_ran_clone.store(true, std::sync::atomic::Ordering::SeqCst);
                        Ok::<(), AppError>(())
                    },
                    move || {
                        hook_entered_tx
                            .send(())
                            .expect("notify post_sync_scan_hook entered");
                        hook_release_rx
                            .recv_timeout(std::time::Duration::from_secs(5))
                            .expect("wait post_sync_scan_hook release");
                    },
                )
                .await
        });

        // 异步等待后台写操作停在写前同步扫描回调处（不阻塞单线程 Tokio 运行时调度）
        tokio::time::timeout(std::time::Duration::from_secs(5), hook_entered_rx)
            .await
            .expect("post_sync_scan_hook should be reached before write epoch")
            .expect("post_sync_scan_hook sender dropped unexpectedly");

        // 3. 在持写期间关闭仓库并重新打开，强制复用同一底层 RepoHandle 并签发新会话代次 gen2
        assert!(
            manager.close_repo(&snap_s1.repo_id),
            "close repo during active write must return true"
        );
        assert!(handle_s1.is_closed(), "关仓后旧句柄会话必须已标记关闭");

        let (handle_s2, snap_s2) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("reopen repo during active write");
        assert!(
            Arc::ptr_eq(&handle_s1, &handle_s2),
            "持写期间关仓再打开应复用同一存活 RepoHandle"
        );
        let gen2 = handle_s2.session_generation();
        assert!(
            gen2 > gen1,
            "重开复用句柄必须签发严格递增的新会话代次 (gen1={gen1}, gen2={gen2})"
        );
        assert_eq!(
            (snap_s2.state_version, snap_s2.index_version),
            before_versions,
            "重开快照版本号必须与重开前完全一致"
        );

        // 放行 post_sync_scan_hook 并严格检查后台任务返回值：因旧会话已关闭必须直接返回 StaleState 且绝未进入写闭包
        hook_release_tx
            .send(())
            .expect("release post_sync_scan_hook");
        let bg_res = bg_write.await.expect("join bg write task");
        let bg_err = bg_res.expect_err("旧会话后台写操作在写前同步完成后必须因会话失效返回错误");
        assert_eq!(
            bg_err.code,
            AppErrorCode::StaleState,
            "旧会话后台写操作必须返回 StaleState，实际: {bg_err:?}"
        );
        assert!(
            !write_op_ran.load(std::sync::atomic::Ordering::SeqCst),
            "后台写操作绝不得进入写闭包或触发写后强制重扫"
        );

        // 核心去混杂断言：重开前后磁盘基线及 state_version / index_version 完全未变
        let after_versions = handle_s2.current_versions();
        assert_eq!(
            after_versions, before_versions,
            "重开前后 state_version 与 index_version 必须严格一致（零强制重扫推进混杂）"
        );
        let after_index_fp = reader::compute_index_fingerprint(handle_s2.git_dir())
            .expect("compute index fingerprint after reopen");
        assert!(
            after_index_fp.content_equals(&before_index_fp),
            "重开前后磁盘 Index 指纹必须保持一致"
        );
        assert_eq!(
            handle_s2.latest_snapshot().head_oid,
            before_head_oid,
            "重开前后 HEAD OID 必须保持一致"
        );
        assert_eq!(
            repo.read_file("target.txt"),
            before_target_bytes,
            "重开前后工作区文件字节必须保持一致"
        );

        // 4. 在完全相同的版本号与磁盘基线下，新会话 gen2 提交旧会话 gen1 的 preparationToken -> 必须被 StaleState 拒绝！
        let stale_err = discard_files_with_trash_target(
            &handle_s2,
            DiscardFilesRequest {
                repo_id: snap_s1.repo_id.clone(),
                paths: vec!["target.txt".to_string()],
                expected_targets: prep_s1.expected_targets.clone(),
                operation_id: "op-r9-p1-03-replay-old-token".to_string(),
                expected_state_version: prep_s1.state_version,
                expected_index_version: prep_s1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("同版本跨会话提交旧会话 preparationToken 必须被拒绝");
        assert_eq!(
            stale_err.code,
            AppErrorCode::StaleState,
            "跨会话重放旧凭据必须返回 StaleState，实际: {stale_err:?}"
        );
        assert_eq!(
            repo.read_file("target.txt"),
            b"dirty-worktree-edit\n",
            "被拒绝后原工作区文件必须完整保留"
        );

        // 额外验证：直接用旧会话 gen1 调用 register_prepared_worktree_targets 也必须被 StaleState 拒绝
        let reg_err = handle_s2
            .register_prepared_worktree_targets(
                gen1,
                after_versions.0,
                after_versions.1,
                HashMap::new(),
            )
            .expect_err("旧会话代次不得登记新的准备记录");
        assert_eq!(reg_err.code, AppErrorCode::StaleState);

        // 5. 在同一新会话 gen2 中正常 prepare → discard 仍必须成功
        let prep_s2 = prepare_discard_files(
            &handle_s2,
            PrepareDiscardFilesRequest {
                repo_id: snap_s1.repo_id.clone(),
                paths: vec!["target.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare discard in session 2");
        assert_ne!(
            prep_s2.expected_targets[0].preparation_token,
            prep_s1.expected_targets[0].preparation_token
        );
        let ok_resp = discard_files_with_trash_target(
            &handle_s2,
            DiscardFilesRequest {
                repo_id: snap_s1.repo_id.clone(),
                paths: vec!["target.txt".to_string()],
                expected_targets: prep_s2.expected_targets,
                operation_id: "op-r9-p1-03-fresh-token".to_string(),
                expected_state_version: prep_s2.state_version,
                expected_index_version: prep_s2.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("同会话新凭据正常 Discard 必须成功");
        assert!(!ok_resp.partial_failure);
        assert_eq!(repo.read_file("target.txt"), b"base-content\n");
    });
}

/// P1-R8-05：恢复权限计算在所有者执行位已符合 Index 目标模式时完整保留原权限（`0740`、`0711`、`0750`、`0751`），
/// 需补所有者执行位时不隐式扩展组/其他用户执行位（`0640 -> 0740`、`0600 -> 0700`、`0644 -> 0744`），
/// 需清除执行位时维持 `0755 -> 0644` 并保留特殊位与 `core.filemode=false` 语义。
#[test]
fn m12_r9_p1_05_restore_mode_preserves_group_and_other_exec_bits() {
    // 1. 跨平台纯函数完整矩阵
    assert_eq!(platform::compute_restored_posix_mode(0o740, true, true), 0o740);
    assert_eq!(platform::compute_restored_posix_mode(0o711, true, true), 0o711);
    assert_eq!(platform::compute_restored_posix_mode(0o750, true, true), 0o750);
    assert_eq!(platform::compute_restored_posix_mode(0o751, true, true), 0o751);
    assert_eq!(platform::compute_restored_posix_mode(0o640, true, true), 0o740);
    assert_eq!(platform::compute_restored_posix_mode(0o600, true, true), 0o700);
    assert_eq!(platform::compute_restored_posix_mode(0o644, true, true), 0o744);
    assert_eq!(platform::compute_restored_posix_mode(0o650, true, true), 0o750);
    assert_eq!(platform::compute_restored_posix_mode(0o755, false, true), 0o644);
    assert_eq!(platform::compute_restored_posix_mode(0o740, false, true), 0o640);
    assert_eq!(platform::compute_restored_posix_mode(0o600, false, true), 0o600);
    assert_eq!(platform::compute_restored_posix_mode(0o611, false, true), 0o611);
    // 保留 setuid/setgid/sticky 等特殊位与文件类型高位
    assert_eq!(
        platform::compute_restored_posix_mode(0o104740, true, true),
        0o104740
    );
    assert_eq!(
        platform::compute_restored_posix_mode(0o102640, true, true),
        0o102740
    );
    assert_eq!(
        platform::compute_restored_posix_mode(0o101755, false, true),
        0o101644
    );
    // core.filemode=false 原样保留
    assert_eq!(platform::compute_restored_posix_mode(0o740, false, false), 0o740);
    assert_eq!(platform::compute_restored_posix_mode(0o640, true, false), 0o640);

    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX 文件恢复权限落盘验证仅在 POSIX 运行");
        return;
    }

    // 2. POSIX 真实端到端整文件 Discard 落盘验证
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r9-p1-05-exec-bits", true);
        repo.git_ok(&["config", "--local", "core.filemode", "true"]);
        let fixtures = [
            ("keep_740.sh", 0o740u32, 0o740u32),
            ("keep_711.sh", 0o711u32, 0o711u32),
            ("keep_750.sh", 0o750u32, 0o750u32),
            ("keep_751.sh", 0o751u32, 0o751u32),
            ("add_owner_exec_640.sh", 0o640u32, 0o740u32),
        ];
        for (name, _, _) in &fixtures {
            repo.write_file(name, b"#!/bin/sh\necho base\n");
            platform::set_file_mode(&repo.path().join(name), 0o755).expect("chmod 755");
            repo.git_ok(&["add", name]);
        }
        repo.git_ok(&["commit", "-m", "feat: seed executable files (100755)"]);

        for (name, dirty_mode, _) in &fixtures {
            repo.write_file(name, b"#!/bin/sh\necho dirty\n");
            platform::set_file_mode(&repo.path().join(name), *dirty_mode)
                .expect("set custom dirty mode");
        }

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p1-05-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r9-p1-05-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let paths: Vec<String> = fixtures.iter().map(|(n, _, _)| (*n).to_string()).collect();
        let prep = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: paths.clone(),
            },
            None,
        )
        .await
        .expect("prepare exec-bit discard batch");
        let resp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths,
                expected_targets: prep.expected_targets,
                operation_id: "op-r9-p1-05-exec-bits".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("discard exec-bit batch must succeed");
        assert!(!resp.partial_failure);

        for (name, dirty_mode, expected_mode) in &fixtures {
            assert_eq!(
                read_posix_mode_octal(&repo.path().join(name)),
                *expected_mode,
                "文件 '{name}'（原权限 0o{dirty_mode:o}，Index 100755）恢复后权限必须为 0o{expected_mode:o}"
            );
            assert_eq!(repo.read_file(name), b"#!/bin/sh\necho base\n");
        }
    });
}
