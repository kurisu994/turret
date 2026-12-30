//! Wave 2A 第 4 轮完整收口回归测试（覆盖全部 14 项确定性修复与 P2-04 测试有效性要求）
//!
//! 严守 D0 测试隔离红线：绝不触碰真实用户 AppData 或真实系统废纸篓，不新增平台 `#[cfg]` 分支。

use super::*;
use crate::desktop::ScopedTestIsolatedRuntimeGuard;
use crate::git::cli_writer::discard_guard::reject_tracked_path_case_alias_or_physical_collision_for_target;
use crate::git::cli_writer::discard_index::DiscardAuthoritativeView;
use crate::ipc::PrepareDiscardFilesRequest;

#[test]
fn m12_r4_p1_r3_05_frontend_formal_ipc_prepare_and_discard_without_internal_probe() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-formal-ipc", true);
        repo.write_file("tracked.txt", b"line1\nline2\nline3\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed formal ipc repo"]);

        repo.write_file("tracked.txt", b"line1-edited\nline2\nline3\n");
        repo.write_file("untracked.txt", b"ut body\n");
        repo.write_file("ut_dir/sub.txt", b"dir child\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-formal-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        // 1. 仅凭正式 IPC `repo_prepare_discard_files_in_state` 获取确认数据（零内部探针！）
        let index_before = fs::read(repo.path().join(".git").join("index")).expect("read index");
        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![
                    "tracked.txt".to_string(),
                    "untracked.txt".to_string(),
                    "ut_dir".to_string(),
                ],
            },
        )
        .await
        .expect("formal prepare_discard_files must succeed");

        assert_eq!(prepared.repo_id, snap0.repo_id);
        assert_eq!(prepared.state_version, snap0.state_version);
        assert_eq!(prepared.index_version, snap0.index_version);
        assert_eq!(prepared.expected_targets.len(), 3);
        assert_eq!(prepared.expected_targets[0].kind, DiscardTargetKind::RegularFile);
        assert!(prepared.expected_targets[0].identity_token.is_some());
        assert!(prepared.expected_targets[0].content_sha256.is_some());
        assert!(prepared.expected_targets[0].byte_len.is_some());
        assert_eq!(prepared.expected_targets[2].kind, DiscardTargetKind::Directory);
        assert_eq!(
            prepared.expected_targets[2].directory_entries.as_deref(),
            Some(&["ut_dir/sub.txt".to_string()][..])
        );

        // 验证预览命令严格只读：不修改工作区、不修改 Index、不创建/写入废纸篓文件
        assert_eq!(repo.read_file("tracked.txt"), b"line1-edited\nline2\nline3\n");
        assert_eq!(repo.read_file("untracked.txt"), b"ut body\n");
        assert_eq!(repo.read_file("ut_dir/sub.txt"), b"dir child\n");
        assert_eq!(
            fs::read(repo.path().join(".git").join("index")).expect("read index after"),
            index_before
        );
        assert!(!data_dir.path().join("trash").exists());

        // 2. 前端原样把预览返回字段提交给正式 IPC `repo_discard_files_in_state`
        let discard_resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared.repo_id,
                paths: prepared
                    .expected_targets
                    .iter()
                    .map(|t| t.repo_path.clone())
                    .collect(),
                expected_targets: prepared.expected_targets,
                operation_id: "op-r4-formal-ipc-discard".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect("formal repo_discard_files using prepared data must succeed");

        assert!(!discard_resp.partial_failure);
        assert!(discard_resp.pending_paths.is_empty());
        assert_eq!(discard_resp.results.len(), 3);
        assert_eq!(repo.read_file("tracked.txt"), b"line1\nline2\nline3\n");
        assert!(!repo.path().join("untracked.txt").exists());
        assert!(!repo.path().join("ut_dir").exists());
        let ut_trashed = PathBuf::from(
            discard_resp.results[1]
                .trashed_path
                .as_deref()
                .expect("untracked file must have trashedPath"),
        );
        assert_eq!(fs::read(&ut_trashed).expect("read trashed ut"), b"ut body\n");

        // 3. 验证 `repo_get_diff` -> `repo_apply_hunk_in_state` 同样仅凭正式 IPC 即可完整构造
        repo.write_file("tracked.txt", b"line1-hunk\nline2\nline3\n");
        let snap1 = state
            .repo_manager
            .get_snapshot(&snap0.repo_id, None)
            .await
            .expect("refresh snap1");
        let handle = state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let diff = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "tracked.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("formal repo_get_diff");
        let _snap2 = crate::commands::repo_apply_hunk_in_state(
            &state,
            ApplyHunkRequest {
                repo_id: diff.repo_id,
                repo_path: diff.repo_path,
                basis: diff.basis,
                action: HunkAction::Stage,
                hunk_index: diff.chunks[0].hunk_index,
                hunk_id: Some(diff.chunks[0].hunk_id.clone()),
                source_fingerprint: diff.source_fingerprint,
                ignore_whitespace: diff.ignore_whitespace,
                operation_id: "op-r4-formal-hunk".to_string(),
                expected_state_version: diff.state_version,
                expected_index_version: diff.index_version,
            },
        )
        .await
        .expect("formal repo_apply_hunk using repo_get_diff must succeed");
        assert_eq!(
            read_index_blob_bytes(&repo, "tracked.txt"),
            b"line1-hunk\nline2\nline3\n"
        );
    });
}

#[test]
fn m12_r4_p2_r3_02_prepare_discard_works_beyond_scan_cache_limit_and_detects_post_prepare_edit() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-cache-overflow", true);
        repo.write_file("z_tail_tracked.txt", b"base\n");
        repo.git_ok(&["add", "z_tail_tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed tail tracked"]);
        repo.write_file("z_tail_tracked.txt", b"dirty-tail\n");
        repo.write_file("z_tail_untracked.txt", b"untracked-tail\n");
        repo.write_file("z_tail_dir/leaf.txt", b"dir-tail\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-overflow-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");
        let handle = state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("get handle");

        // 模拟大仓超过 16,384 扫描缓存上限：目标落在 published_worktree_targets 范围之外
        handle.clear_published_worktree_targets_for_test();

        // 1. 通过正式 `repo_prepare_discard_files_in_state` 按需计算并登记确认基线，随后 Discard 必须全部成功
        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![
                    "z_tail_tracked.txt".to_string(),
                    "z_tail_untracked.txt".to_string(),
                    "z_tail_dir".to_string(),
                ],
            },
        )
        .await
        .expect("on-demand prepare must succeed even when scan cache did not include targets");
        assert_eq!(prepared.expected_targets.len(), 3);

        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared.repo_id,
                paths: vec![
                    "z_tail_tracked.txt".to_string(),
                    "z_tail_untracked.txt".to_string(),
                    "z_tail_dir".to_string(),
                ],
                expected_targets: prepared.expected_targets,
                operation_id: "op-r4-overflow-discard".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect("discard beyond scan cache cap must succeed via on-demand prepared baseline");
        assert!(!resp.partial_failure);
        assert_eq!(resp.results.len(), 3);
        assert_eq!(repo.read_file("z_tail_tracked.txt"), b"base\n");
        assert!(!repo.path().join("z_tail_untracked.txt").exists());
        assert!(!repo.path().join("z_tail_dir").exists());

        // 2. 反向校验：按需准备之后若文件被外部修改，即便处于缓存上限之外仍必须检出漂移并拒绝！
        repo.write_file("z_tail_tracked.txt", b"edit-1\n");
        let snap1 = state
            .repo_manager
            .get_snapshot(&snap0.repo_id, None)
            .await
            .expect("refresh snap1");
        handle.clear_published_worktree_targets_for_test();
        let prep2 = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["z_tail_tracked.txt".to_string()],
            },
        )
        .await
        .expect("second on-demand prepare");
        repo.write_file("z_tail_tracked.txt", b"edit-2-after-prepare\n");

        let err = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prep2.repo_id,
                paths: vec!["z_tail_tracked.txt".to_string()],
                expected_targets: prep2.expected_targets,
                operation_id: "op-r4-overflow-post-edit".to_string(),
                expected_state_version: prep2.state_version,
                expected_index_version: prep2.index_version,
            },
        )
        .await
        .expect_err("post-prepare edit must be rejected even outside scan cache cap");
        assert_eq!(err.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("z_tail_tracked.txt"), b"edit-2-after-prepare\n");
    });
}

#[test]
fn m12_r4_p1_r3_02_batch_tracked_discard_succeeds_without_stat_cache_self_kill_and_rejects_external_index_change()
{
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-batch-restore", true);
        for name in ["f1.txt", "f2.txt", "f3.txt", "f4.txt"] {
            repo.write_file(name, format!("base-{name}\n").as_bytes());
        }
        repo.git_ok(&["add", "f1.txt", "f2.txt", "f3.txt", "f4.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed 4 tracked files"]);

        // 修改全部 4 个已跟踪文件（使 git restore --worktree 每次恢复都会刷新 .git/index 的 stat 缓存字节）
        for name in ["f1.txt", "f2.txt", "f3.txt", "f4.txt"] {
            repo.write_file(name, format!("dirty-{name}-modified-longer\n").as_bytes());
        }

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-batch-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        // 1. 无外部修改对照组：4 个已跟踪文件批量 Discard 必须全部成功，绝不自误杀
        let paths = vec![
            "f1.txt".to_string(),
            "f2.txt".to_string(),
            "f3.txt".to_string(),
            "f4.txt".to_string(),
        ];
        let prep = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: paths.clone(),
            },
        )
        .await
        .expect("prepare 4 tracked files");

        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prep.repo_id,
                paths,
                expected_targets: prep.expected_targets,
                operation_id: "op-r4-batch-4-ok".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("batch discard of 4 tracked files must succeed completely");

        assert!(
            !resp.partial_failure,
            "4 tracked files batch must NOT suffer stat-cache self-kill: {:?}",
            resp.error_message
        );
        assert!(resp.pending_paths.is_empty());
        assert_eq!(resp.results.len(), 4);
        for name in ["f1.txt", "f2.txt", "f3.txt", "f4.txt"] {
            assert_eq!(repo.read_file(name), format!("base-{name}\n").as_bytes());
        }

        // 2. 外部修改 Index 语义内容对照组：恢复第 1 项后外部 stage 一个新 blob 改动 Index，第 2 项必须被拒绝并明确报告 Index 语义变更
        repo.write_file("f1.txt", b"dirty-1\n");
        repo.write_file("f2.txt", b"dirty-2\n");
        repo.write_file("extra_stage.txt", b"external index mutation\n");
        let snap1 = state
            .repo_manager
            .get_snapshot(&snap0.repo_id, None)
            .await
            .expect("refresh snap1");
        let handle = state.repo_manager.get_handle(&snap0.repo_id).expect("handle");
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-batch-trash");
        let prep_mut = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["f1.txt".to_string(), "f2.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare pair");

        let repo_path_hook = repo.path().to_path_buf();
        let env_state_hook = repo.env_state.clone();
        let extra_envs_hook = repo.isolated_git_envs();
        let resp_mut = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: prep_mut.repo_id,
                paths: vec!["f1.txt".to_string(), "f2.txt".to_string()],
                expected_targets: prep_mut.expected_targets,
                operation_id: "op-r4-external-index-mut".to_string(),
                expected_state_version: prep_mut.state_version,
                expected_index_version: prep_mut.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                before_restore_item: Some(Box::new(move |idx| {
                    if idx == 1 {
                        let out = build_isolated_test_git_cmd(
                            &env_state_hook,
                            &repo_path_hook,
                            &["add", "extra_stage.txt"],
                            &extra_envs_hook,
                        )
                        .output()
                        .expect("spawn external git add");
                        assert!(out.status.success(), "external git add must succeed");
                    }
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect("partial result must be returned when external index change occurs at item 1");

        assert!(resp_mut.partial_failure);
        assert_eq!(resp_mut.results.len(), 1);
        assert_eq!(resp_mut.results[0].repo_path, "f1.txt");
        assert_eq!(resp_mut.pending_paths.len(), 1);
        assert_eq!(resp_mut.pending_paths[0].repo_path, "f2.txt");
        let err_msg = resp_mut
            .error_message
            .as_deref()
            .expect("external index mutation must report reason");
        assert!(
            err_msg.contains("Index") && err_msg.contains("语义"),
            "error message must report semantic Index change, got: {err_msg}"
        );
        assert_eq!(repo.read_file("f1.txt"), b"base-f1.txt\n");
        assert_eq!(repo.read_file("f2.txt"), b"dirty-2\n");
    });
}

#[test]
fn m12_r4_p1_04_untracked_gitignore_discard_reaudits_newly_ignored_file() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-p104-exclude", true);
        // .git/info/exclude 忽略 foo.txt；未跟踪 .gitignore 反向放行 !foo.txt
        let exclude_path = repo.path().join(".git").join("info").join("exclude");
        if let Some(info_dir) = exclude_path.parent() {
            fs::create_dir_all(info_dir).expect("create .git/info dir");
        }
        let mut exclude_content = fs::read(&exclude_path).unwrap_or_default();
        exclude_content.extend_from_slice(b"\nfoo.txt\n");
        fs::write(&exclude_path, exclude_content).expect("write info/exclude");

        repo.write_file(".gitignore", b"!foo.txt\n");
        repo.write_file("foo.txt", b"precious-becomes-ignored\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p104-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        // 此时因为未跟踪 .gitignore 含 !foo.txt，两个文件均可见且可通过准备命令拿到确认锚点
        let prep = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![".gitignore".to_string(), "foo.txt".to_string()],
            },
        )
        .await
        .expect("prepare [.gitignore, foo.txt] should succeed before discard");

        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prep.repo_id,
                paths: vec![".gitignore".to_string(), "foo.txt".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-r4-p104-unignore-batch".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("batch discard should return partial summary after .gitignore changes ignore scope");

        assert!(resp.partial_failure);
        assert_eq!(resp.results.len(), 1);
        assert_eq!(resp.results[0].repo_path, ".gitignore");
        assert!(resp.results[0].trashed_path.is_some());
        assert_eq!(resp.pending_paths.len(), 1);
        assert_eq!(resp.pending_paths[0].repo_path, "foo.txt");
        let msg = resp
            .error_message
            .as_deref()
            .expect("must report ignore scope change reason");
        assert!(
            msg.contains("忽略"),
            "error message must explain foo.txt became ignored, got: {msg}"
        );
        // 决定性安全断言：foo.txt 必须仍保留在工作区，绝未被移入废纸篓
        assert_eq!(
            repo.read_file("foo.txt"),
            b"precious-becomes-ignored\n",
            "foo.txt became ignored after trashing .gitignore and MUST remain in worktree"
        );
    });
}

#[test]
fn m12_r4_p0_02_assume_unchanged_and_skip_worktree_with_ita_rejected_by_file_and_hunk_discard() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-p002-flags", true);
        repo.write_file("ita_assume.txt", b"unique-assume-unchanged-content\n");
        repo.write_file("ita_skip.txt", b"unique-skip-worktree-content\n");

        // 先对两个文件执行 git add -N，通过正式 Diff 流程取得真实 source_fingerprint（P2-R4-02）
        repo.git_ok(&["add", "-N", "ita_assume.txt", "ita_skip.txt"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p002-data");
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p002-trash");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap_pre = state.open_repo(repo.path()).await.expect("open repo");
        let handle = state.repo_manager.get_handle(&snap_pre.repo_id).expect("handle");

        let mut real_fps = std::collections::HashMap::new();
        for file_name in ["ita_assume.txt", "ita_skip.txt"] {
            let diff = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap_pre.repo_id.clone(),
                    repo_path: file_name.to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap_pre.state_version,
                    index_version: snap_pre.index_version,
                    request_id: None,
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read real diff before assume-unchanged/skip-worktree");
            real_fps.insert(file_name, diff.source_fingerprint);
        }

        // 再分别叠加 --assume-unchanged 与 --skip-worktree 并刷新快照
        repo.git_ok(&["update-index", "--assume-unchanged", "ita_assume.txt"]);
        repo.git_ok(&["update-index", "--skip-worktree", "ita_skip.txt"]);
        let snap0 = handle.refresh_snapshot(None).await.expect("refresh after flags");

        for (file_name, expected_bytes) in [
            ("ita_assume.txt", b"unique-assume-unchanged-content\n".as_slice()),
            ("ita_skip.txt", b"unique-skip-worktree-content\n".as_slice()),
        ] {
            // 1. 正式预览命令必须拒绝 ITA + assume-unchanged / skip-worktree
            let prep_err = crate::commands::repo_prepare_discard_files_in_state(
                &state,
                PrepareDiscardFilesRequest {
                    repo_id: snap0.repo_id.clone(),
                    paths: vec![file_name.to_string()],
                },
            )
            .await
            .expect_err("prepare_discard_files must reject ITA with CE_VALID/CE_SKIP_WORKTREE");
            assert_eq!(prep_err.code, AppErrorCode::InvalidInput);
            assert!(
                prep_err.message.contains("intent-to-add"),
                "expected ITA message, got: {}",
                prep_err.message
            );

            // 2. 直接调用 discard_files_with_trash_target（即使带上锚点）也必须因 CE_INTENT_TO_ADD 拒绝并保留内容
            let cur_snap = handle.latest_snapshot();
            let direct_expected = probe_expected_targets(handle.worktree_root(), &[file_name]);
            let disc_err = discard_files_with_trash_target(
                &handle,
                DiscardFilesRequest {
                    repo_id: cur_snap.repo_id.clone(),
                    paths: vec![file_name.to_string()],
                    expected_targets: direct_expected,
                    operation_id: format!("op-r4-p002-disc-{file_name}"),
                    expected_state_version: cur_snap.state_version,
                    expected_index_version: cur_snap.index_version,
                },
                TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
                None,
            )
            .await
            .expect_err("discard_files must reject ITA + assume-unchanged/skip-worktree");
            assert_eq!(disc_err.code, AppErrorCode::InvalidInput);
            assert!(
                disc_err.message.contains("intent-to-add"),
                "expected ITA rejection, got: {}",
                disc_err.message
            );
            assert_eq!(repo.read_file(file_name), expected_bytes);

            // 3. Hunk Discard 必须使用正式流程取得的真实指纹并精确命中 ITA 检查（拒绝原因必须明确来自 intent-to-add，P2-R4-02）
            let cur_snap2 = handle.latest_snapshot();
            let real_fp = real_fps.get(file_name).expect("real fp").clone();
            let hunk_err = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: cur_snap2.repo_id.clone(),
                    repo_path: file_name.to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Discard,
                    hunk_index: 0,
                    hunk_id: Some("hunk-0".to_string()),
                    source_fingerprint: real_fp,
                    ignore_whitespace: false,
                    operation_id: format!("op-r4-p002-hunk-{file_name}"),
                    expected_state_version: cur_snap2.state_version,
                    expected_index_version: cur_snap2.index_version,
                },
                None,
            )
            .await
            .expect_err("hunk discard must reject ITA + assume-unchanged/skip-worktree");
            assert_eq!(
                hunk_err.code,
                AppErrorCode::InvalidInput,
                "Hunk ITA rejection must be InvalidInput (not early StaleState): {}",
                hunk_err.message
            );
            assert!(
                hunk_err.message.contains("intent-to-add"),
                "Hunk ITA rejection must come from ITA check, got: {}",
                hunk_err.message
            );
            assert_eq!(repo.read_file(file_name), expected_bytes);
        }
    });
}

#[test]
fn m12_r4_p0_07_isolated_freeze_failure_propagates_and_system_trash_rejected_fail_closed() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-p007-freeze", true);
        repo.write_file("protected.txt", b"never-hit-system-trash\n");

        let outer = ExclusiveTempDir::new_or_panic("turret-m12-r4-p007-outer");
        let bad_data_path = outer.path().join("freeze-bad-data");
        fs::write(&bad_data_path, b"not-a-directory").expect("plant blocking file");

        // 1. 构造期冻结失败：之后即使把阻塞文件删掉换成合法目录，冻结失败错误也必须持久保留并传递到所有入口！
        let state = crate::AppState::with_data_dir(&bad_data_path);
        state.set_git_env_overrides(repo.isolated_git_envs());
        fs::remove_file(&bad_data_path).expect("remove blocker");
        fs::create_dir(&bad_data_path).expect("replace with valid dir after freeze failed");

        let snap0 = state.open_repo(repo.path()).await.expect("open repo");
        let handle = state.repo_manager.get_handle(&snap0.repo_id).expect("handle");

        assert!(
            state.resolve_trash_target().is_err(),
            "AppState must keep frozen failure error"
        );
        assert!(
            resolve_default_trash_target(&handle).is_err(),
            "standalone discard resolve_default_trash_target must inherit frozen failure error"
        );

        let expected = probe_expected_targets(handle.worktree_root(), &["protected.txt"]);
        let err_default = discard_files(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["protected.txt".to_string()],
                expected_targets: expected.clone(),
                operation_id: "op-r4-p007-default".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("standalone discard_files must fail closed when freeze failed");
        assert_eq!(err_default.code, AppErrorCode::InvalidInput);

        // 显式传 TrashTarget::System 同样必须 fail-closed 拒绝（绝不触碰真实系统废纸篓！）
        let err_sys_on_frozen_fail = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["protected.txt".to_string()],
                expected_targets: expected.clone(),
                operation_id: "op-r4-p007-sys-frozen".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::System,
            None,
        )
        .await
        .expect_err("explicit TrashTarget::System must fail closed when handle freeze failed");
        assert_eq!(err_sys_on_frozen_fail.code, AppErrorCode::InvalidInput);
        assert_eq!(repo.read_file("protected.txt"), b"never-hit-system-trash\n");

        // 2. 合法隔离句柄下显式传 TrashTarget::System 必须拒绝
        let ok_data_dir = outer.path().join("valid-iso-data");
        fs::create_dir(&ok_data_dir).expect("create valid iso dir");
        let ok_state = crate::AppState::with_data_dir(&ok_data_dir);
        ok_state.set_git_env_overrides(repo.isolated_git_envs());
        let ok_snap = ok_state.open_repo(repo.path()).await.expect("open ok repo");
        let ok_handle = ok_state
            .repo_manager
            .get_handle(&ok_snap.repo_id)
            .expect("ok handle");
        let err_sys_on_iso = discard_files_with_trash_target(
            &ok_handle,
            DiscardFilesRequest {
                repo_id: ok_snap.repo_id.clone(),
                paths: vec!["protected.txt".to_string()],
                expected_targets: expected,
                operation_id: "op-r4-p007-sys-iso".to_string(),
                expected_state_version: ok_snap.state_version,
                expected_index_version: ok_snap.index_version,
            },
            TrashTarget::System,
            None,
        )
        .await
        .expect_err("explicit TrashTarget::System must be rejected on isolated RepoHandle");
        assert_eq!(err_sys_on_iso.code, AppErrorCode::InvalidInput);

        // 3. 进程级隔离模式或进程隔离初始化失败时，底层 platform::move_*_to_trash_with_target* 拒绝 TrashTarget::System
        let _failed_iso_guard = ScopedTestIsolatedRuntimeGuard::install_failed(
            AppError::invalid_input("模拟进程隔离启动初始化失败"),
        );
        let probe_file = repo.path().join("protected.txt");
        let plat_err = platform::move_path_to_trash_with_target(&probe_file, &TrashTarget::System)
            .expect_err("platform::move_path_to_trash_with_target must fail closed for System in failed isolated mode");
        assert_eq!(plat_err.kind(), std::io::ErrorKind::PermissionDenied);

        let pinned_root =
            platform::open_pinned_directory_nofollow(repo.path()).expect("pin worktree root");
        let leaf_id = platform::symlink_file_identity(&probe_file).expect("leaf id");
        let disp = platform::move_pinned_child_to_trash_with_target_and_barrier(
            &pinned_root,
            std::ffi::OsStr::new("protected.txt"),
            leaf_id,
            false,
            false,
            &probe_file,
            &TrashTarget::System,
            || Ok(()),
        );
        match disp {
            platform::TrashMoveDisposition::ConfirmedNotMoved(err) => {
                assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
            }
            other => panic!("expected ConfirmedNotMoved(PermissionDenied), got: {other:?}"),
        }
        assert_eq!(repo.read_file("protected.txt"), b"never-hit-system-trash\n");
    });
}

#[test]
fn m12_r4_p1_05_temp_file_spawn_and_join_failures_preserve_prior_results_and_trashed_path() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-p105-inject", true);
        repo.write_file("a.txt", b"a-base\n");
        repo.write_file("b.txt", b"b-base\n");
        repo.git_ok(&["add", "a.txt", "b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed a and b"]);

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p105-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p105-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 第 2 个已跟踪项注入临时 pathspec 创建失败 -> 第 1 项恢复回执必须完整保留
        repo.write_file("a.txt", b"a-dirty\n");
        repo.write_file("b.txt", b"b-dirty\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let prep1 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["a.txt".to_string(), "b.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare temp failure");
        let resp_tmp = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: prep1.repo_id,
                paths: vec!["a.txt".to_string(), "b.txt".to_string()],
                expected_targets: prep1.expected_targets,
                operation_id: "op-r4-p105-tmp".to_string(),
                expected_state_version: prep1.state_version,
                expected_index_version: prep1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                inject_temp_file_failure_at_tracked_item: Some(1),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect("temp file failure at item 2 must return partial summary");
        assert!(resp_tmp.partial_failure);
        assert_eq!(resp_tmp.results.len(), 1);
        assert_eq!(resp_tmp.results[0].repo_path, "a.txt");
        assert_eq!(resp_tmp.results[0].kind, DiscardFileOutcomeKind::RestoredTracked);
        assert_eq!(resp_tmp.pending_paths.len(), 1);
        assert_eq!(resp_tmp.pending_paths[0].repo_path, "b.txt");
        assert_eq!(repo.read_file("a.txt"), b"a-base\n");
        assert_eq!(repo.read_file("b.txt"), b"b-dirty\n");

        // 2. 第 2 个已跟踪项注入子进程启动失败 -> 第 1 项恢复回执必须完整保留
        repo.write_file("a.txt", b"a-dirty-2\n");
        repo.write_file("b.txt", b"b-dirty-2\n");
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let prep2 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["a.txt".to_string(), "b.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare spawn failure");
        let resp_spawn = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: prep2.repo_id,
                paths: vec!["a.txt".to_string(), "b.txt".to_string()],
                expected_targets: prep2.expected_targets,
                operation_id: "op-r4-p105-spawn".to_string(),
                expected_state_version: prep2.state_version,
                expected_index_version: prep2.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                inject_spawn_failure_at_tracked_item: Some(1),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect("spawn failure at item 2 must return partial summary");
        assert!(resp_spawn.partial_failure);
        assert_eq!(resp_spawn.results.len(), 1);
        assert_eq!(resp_spawn.results[0].repo_path, "a.txt");
        assert_eq!(resp_spawn.pending_paths.len(), 1);
        assert_eq!(resp_spawn.pending_paths[0].repo_path, "b.txt");
        assert_eq!(repo.read_file("a.txt"), b"a-base\n");
        assert_eq!(repo.read_file("b.txt"), b"b-dirty-2\n");

        // 3. 第 2 个未跟踪项注入阻塞任务 Join 异常 -> 第 1 项成功回收记录及 trashedPath 必须完整保留！
        repo.write_file("ut1.txt", b"ut1-body\n");
        repo.write_file("ut2.txt", b"ut2-body\n");
        let snap3 = handle.refresh_snapshot(None).await.expect("refresh snap3");
        let prep3 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap3.repo_id.clone(),
                paths: vec!["ut1.txt".to_string(), "ut2.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare join failure");
        let resp_join = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: prep3.repo_id,
                paths: vec!["ut1.txt".to_string(), "ut2.txt".to_string()],
                expected_targets: prep3.expected_targets,
                operation_id: "op-r4-p105-join".to_string(),
                expected_state_version: prep3.state_version,
                expected_index_version: prep3.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                inject_trash_join_failure_at_untracked_item: Some(1),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect("blocking join failure at item 2 must preserve item 1 trashedPath");
        assert!(resp_join.partial_failure);
        assert_eq!(resp_join.results.len(), 1);
        assert_eq!(resp_join.results[0].repo_path, "ut1.txt");
        assert_eq!(resp_join.results[0].kind, DiscardFileOutcomeKind::TrashedUntracked);
        let trashed_p = PathBuf::from(
            resp_join.results[0]
                .trashed_path
                .as_deref()
                .expect("item 1 trashedPath must be preserved"),
        );
        assert_eq!(fs::read(&trashed_p).expect("read trashed ut1"), b"ut1-body\n");
        assert_eq!(resp_join.pending_paths.len(), 1);
        assert_eq!(resp_join.pending_paths[0].repo_path, "ut2.txt");
        assert_eq!(repo.read_file("ut2.txt"), b"ut2-body\n");
    });
}

#[test]
fn m12_r4_p1_n03_windows_backslash_case_alias_rejected_while_posix_backslash_remains_literal() {
    let dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p1n03");
    fs::create_dir_all(dir.path().join("Src/Sub")).expect("create Src/Sub");
    let tracked_file = dir.path().join("Src/Tracked.txt");
    fs::write(&tracked_file, b"tracked\n").expect("write tracked");
    let hardlink_alias = dir.path().join("completely_different_name.txt");
    fs::hard_link(&tracked_file, &hardlink_alias).expect("create hardlink with different folded key");

    let mut view = DiscardAuthoritativeView::default();
    view.stage0_entries
        .insert(b"Src/Tracked.txt".to_vec(), (0o100644, "a".repeat(40)));
    view.stage0_entries
        .insert(b"Src/Sub/child.txt".to_vec(), (0o100644, "b".repeat(40)));
    view.dir_prefixes.insert(b"Src".to_vec());
    view.dir_prefixes.insert(b"Src/Sub".to_vec());

    // 1. Windows 目标：反斜杠 + 大小写组合必须被判定为已跟踪路径别名并拒绝
    for (raw, is_dir) in [
        (b"src\\tracked.txt".as_slice(), false),
        (b"SRC\\TRACKED.TXT".as_slice(), false),
        (b"Src\\Tracked.txt".as_slice(), false),
        (b"src\\sub".as_slice(), true),
    ] {
        let label = String::from_utf8_lossy(raw);
        let err = reject_tracked_path_case_alias_or_physical_collision_for_target(
            dir.path(),
            raw,
            is_dir,
            None,
            &[],
            &[],
            &view,
            true,
            PlatformTarget::Windows,
            &label,
            "执行 Discard",
        )
        .expect_err("Windows backslash/case alias must be rejected");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }

    // 2. POSIX 目标（大小写敏感）：反斜杠是合法普通文件名字符，不得误判为 `Src/Tracked.txt`
    assert!(
        reject_tracked_path_case_alias_or_physical_collision_for_target(
            dir.path(),
            b"Src\\Tracked.txt",
            false,
            None,
            &[],
            &[],
            &view,
            true,
            PlatformTarget::Linux,
            "Src\\Tracked.txt",
            "执行 Discard",
        )
        .is_ok(),
        "POSIX literal backslash filename must remain distinct from slash-separated path"
    );

    // 3. 物理身份核验不依赖折叠键命中：即使名称完全不同（硬链接），仍能检出同一底层物理节点并拒绝！
    let hl_id = platform::symlink_file_identity(&hardlink_alias).expect("hardlink identity");
    let err_phys = reject_tracked_path_case_alias_or_physical_collision_for_target(
        dir.path(),
        b"completely_different_name.txt",
        false,
        Some(hl_id),
        &[],
        &[],
        &view,
        true,
        PlatformTarget::MacOs,
        "completely_different_name.txt",
        "执行 Discard",
    )
    .expect_err("physical FileIdentity collision must be detected without folded-key hit");
    assert_eq!(err_phys.code, AppErrorCode::InvalidInput);
    assert!(err_phys.message.contains("同一物理文件节点"));
}

#[test]
fn m12_r4_p1_r3_04_p2_r3_03_gitignore_commit_state_machine_preserves_files_and_cleans_temps() {
    let dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p1r304");
    let pinned = platform::open_pinned_directory_nofollow(dir.path()).expect("pin dir");

    // 1. expected_old=None 且并发创建目标：绝不删除外部新建目标，且临时文件与清理守卫必须零残留
    let tmp_name_1 = ".turret-gitignore-r4-1.tmp";
    let (tmp_info_1, mut tmp_file_1) = pinned
        .create_child_file_exclusive_nofollow(tmp_name_1)
        .expect("create tmp1");
    std::io::Write::write_all(&mut tmp_file_1, b"new-rule\n").expect("write tmp1");
    tmp_file_1.sync_all().expect("sync tmp1");

    let target_path = dir.path().join(".gitignore");
    let target_for_barrier = target_path.clone();
    let err_excl = pinned
        .commit_verified_temp_child_cas_with_barrier(
            tmp_name_1,
            tmp_info_1.identity,
            tmp_file_1,
            b"new-rule\n",
            ".gitignore",
            None,
            move || {
                fs::write(&target_for_barrier, b"concurrent-user-gitignore\n")
                    .expect("plant concurrent .gitignore");
                Ok(())
            },
        )
        .expect_err("concurrently created target must not be overwritten");
    assert_eq!(err_excl.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        fs::read(&target_path).expect("read concurrent target"),
        b"concurrent-user-gitignore\n"
    );

    // 检查目录内无任何 .turret-gitignore-* / .turret-tmp-cleanup-* 临时文件残留（P2-R3-03）
    let leftovers: Vec<String> = fs::read_dir(dir.path())
        .expect("list dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".turret-gitignore-") || n.starts_with(".turret-tmp-cleanup-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "commit error path must clean up all temp files: {leftovers:?}"
    );

    // 2. expected_old=Some 且目标内容在提交前被修改 -> 原子交换校验不匹配后回滚并零临时文件残留
    let old_id = platform::symlink_file_identity(&target_path).expect("old id");
    let tmp_name_2 = ".turret-gitignore-r4-2.tmp";
    let (tmp_info_2, mut tmp_file_2) = pinned
        .create_child_file_exclusive_nofollow(tmp_name_2)
        .expect("create tmp2");
    std::io::Write::write_all(&mut tmp_file_2, b"concurrent-user-gitignore\nadded.log\n")
        .expect("write tmp2");
    tmp_file_2.sync_all().expect("sync tmp2");

    let target_for_edit = target_path.clone();
    let err_swap = pinned
        .commit_verified_temp_child_cas_with_barrier(
            tmp_name_2,
            tmp_info_2.identity,
            tmp_file_2,
            b"concurrent-user-gitignore\nadded.log\n",
            ".gitignore",
            Some((old_id, b"concurrent-user-gitignore\n")),
            move || {
                fs::write(&target_for_edit, b"edited-before-swap\n").expect("edit before swap");
                Ok(())
            },
        )
        .expect_err("modified target before swap must roll back and fail");
    assert_eq!(err_swap.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        fs::read(&target_path).expect("read rolled-back target"),
        b"edited-before-swap\n"
    );
    let leftovers2: Vec<String> = fs::read_dir(dir.path())
        .expect("list dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".turret-gitignore-") || n.starts_with(".turret-tmp-cleanup-"))
        .collect();
    assert!(
        leftovers2.is_empty(),
        "rollback path must clean up all temp files: {leftovers2:?}"
    );
    // 3. P1-R4-07 / P2-R4-02：补齐 Windows 替换失败、备份查询 I/O 错误、验证 I/O 错误及反向替换失败的状态分类覆盖
    let fake_target = PathBuf::from("C:/repo/.gitignore");
    let fake_backup = PathBuf::from("C:/repo/.turret-gitignore-bak.tmp");
    let fake_tmp = PathBuf::from("C:/repo/.turret-gitignore-new.tmp");
    let fake_rbk = PathBuf::from("C:/repo/.turret-gitignore-rbk.tmp");
    let win_1177 = std::io::Error::from_raw_os_error(1177);
    let win_1176 = std::io::Error::from_raw_os_error(1176);

    // 3a. 备份查询发生 I/O 错误时绝不可把备份视作不存在并清理临时文件
    match platform::classify_windows_replace_failure(
        &win_1177,
        &fake_target,
        &fake_backup,
        &fake_tmp,
        &platform::WinPathVerifyOutcome::Matched,
        &platform::WinPathVerifyOutcome::IoError("ERROR_SHARING_VIOLATION".to_string()),
        &platform::WinPathVerifyOutcome::Matched,
    ) {
        platform::WinReplaceFailureAction::PreserveAllPartialFailure(err) => {
            let msg = err.to_string();
            assert!(msg.contains("REPLACE_PARTIAL_FAILURE"));
            assert!(msg.contains("ERROR_SHARING_VIOLATION"));
        }
        platform::WinReplaceFailureAction::SafeBeforeSwapCleanup => {
            panic!("backup query I/O error must preserve all files")
        }
    }

    // 3b. P2-R5-01：进入真实生产后置验证控制流 `execute_windows_post_swap_verification`（主替换已成功，随后备份或目标核验返回 I/O 错误），
    //     严格断言返回 SWAP_VERIFY_IO_ERROR、绝不触发反向替换、绝不清理任何文件！
    let mut rollback_calls = 0usize;
    let mut cleanup_calls = 0usize;
    let post_swap_backup_io = platform::execute_windows_post_swap_verification(
        &fake_target,
        &fake_backup,
        || {
            Err(std::io::Error::other(
                "Win32 GetFileType query failed (os error 5): access denied",
            ))
        },
        || Ok(true),
        || {
            cleanup_calls += 1;
            Ok(())
        },
        || {
            rollback_calls += 1;
            Ok(None)
        },
        |_| {
            (
                platform::WinPathVerifyOutcome::Matched,
                platform::WinPathVerifyOutcome::Matched,
                None,
            )
        },
    )
    .expect_err("backup read/GetFileType I/O error after swap MUST fail closed");
    assert!(
        post_swap_backup_io.to_string().contains("SWAP_VERIFY_IO_ERROR"),
        "got: {post_swap_backup_io}"
    );
    assert_eq!(
        rollback_calls, 0,
        "backup verification I/O error MUST NOT trigger rollback ReplaceFileW"
    );
    assert_eq!(
        cleanup_calls, 0,
        "backup verification I/O error MUST NOT delete backup file"
    );

    let mut target_io_rollback_calls = 0usize;
    let mut target_io_cleanup_calls = 0usize;
    let post_swap_target_io = platform::execute_windows_post_swap_verification(
        &fake_target,
        &fake_backup,
        || Ok(true),
        || Err(std::io::Error::other("GetFileInformationByHandle failed")),
        || {
            target_io_cleanup_calls += 1;
            Ok(())
        },
        || {
            target_io_rollback_calls += 1;
            Ok(None)
        },
        |_| {
            (
                platform::WinPathVerifyOutcome::Matched,
                platform::WinPathVerifyOutcome::Matched,
                None,
            )
        },
    )
    .expect_err("target read I/O error after swap MUST fail closed");
    assert!(
        post_swap_target_io.to_string().contains("SWAP_VERIFY_IO_ERROR"),
        "got: {post_swap_target_io}"
    );
    assert_eq!(target_io_rollback_calls, 0);
    assert_eq!(target_io_cleanup_calls, 0);

    // 3c. 反向替换失败后如实核实并报告各路径真实状态（不存在/查询错误），绝不虚假宣称原备份仍存在
    let rb_err = platform::format_windows_rollback_failure(
        &win_1176,
        &fake_target,
        &fake_backup,
        Some(&fake_rbk),
        &platform::WinPathVerifyOutcome::NotFound,
        &platform::WinPathVerifyOutcome::IoError("backup metadata io error".to_string()),
        Some(&platform::WinPathVerifyOutcome::Matched),
    );
    let rb_msg = rb_err.to_string();
    assert!(rb_msg.contains("ROLLBACK_FAILED"));
    assert!(rb_msg.contains("[不存在]"));
    assert!(rb_msg.contains("backup metadata io error"));
    assert!(!rb_msg.contains("原文件备份仍保留"));
}

#[test]
fn m12_r4_p1_r3_06_chunked_read_and_hash_respects_mid_read_cancellation() {
    let dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p1r306");
    let big_file = dir.path().join("chunked.bin");
    // 构造 256 KiB（4 个 64 KiB 分块），通过分块回调在真正读取完第 1 块后触发取消（P2-R4-02）
    let payload = vec![b'X'; 256 * 1024];
    fs::write(&big_file, &payload).expect("write 256 KiB file");

    // 1. 分块读取进行中（完成第 1 个 64 KiB 块后）触发取消，必须立即中断并返回 Cancelled
    let cancel_mid_read = CancellationToken::new();
    let cancel_read_cb = cancel_mid_read.clone();
    let mut read_chunks_seen = 0usize;
    let mut f1 = fs::File::open(&big_file).expect("open f1");
    let err_read_cancel = reader::read_open_file_bounded_cancellable_with_chunk_hook(
        &mut f1,
        Some(payload.len() as u64),
        1024 * 1024,
        Some(&cancel_mid_read),
        "chunked.bin",
        &mut |chunk_idx| {
            read_chunks_seen = chunk_idx;
            if chunk_idx == 1 {
                cancel_read_cb.cancel();
            }
        },
    )
    .expect_err("mid-read cancellation must return Cancelled");
    assert_eq!(err_read_cancel.code, AppErrorCode::Cancelled);
    assert_eq!(
        read_chunks_seen, 1,
        "must stop immediately after chunk 1 without reading all 4 chunks"
    );

    // 2. 分块全量哈希进行中（完成第 1 个 64 KiB 块后）触发取消，必须立即中断并返回 Cancelled
    let cancel_mid_hash = CancellationToken::new();
    let cancel_hash_cb = cancel_mid_hash.clone();
    let mut hash_chunks_seen = 0usize;
    let mut f2 = fs::File::open(&big_file).expect("open f2");
    let err_hash_cancel = reader::hash_open_file_full_cancellable_with_chunk_hook(
        &mut f2,
        payload.len() as u64,
        Some(&cancel_mid_hash),
        "chunked.bin",
        &mut |chunk_idx| {
            hash_chunks_seen = chunk_idx;
            if chunk_idx == 1 {
                cancel_hash_cb.cancel();
            }
        },
    )
    .expect_err("mid-hash cancellation must return Cancelled");
    assert_eq!(err_hash_cancel.code, AppErrorCode::Cancelled);
    assert_eq!(
        hash_chunks_seen, 1,
        "hash must stop immediately after chunk 1 without reading all 4 chunks"
    );

    // 3. 有界上限校验（max_bytes < 文件体积）必须直接拒绝而不全量读入
    let mut f3 = fs::File::open(&big_file).expect("open f3");
    let err_cap = reader::read_open_file_bounded_cancellable(
        &mut f3,
        None,
        64 * 1024,
        None,
        "chunked.bin",
    )
    .expect_err("file exceeding max_bytes must fail");
    assert_eq!(err_cap.code, AppErrorCode::InvalidInput);

    // 4. 未取消时正常完成全量分块读取与哈希
    let mut f4 = fs::File::open(&big_file).expect("open f4");
    let read_back = reader::read_open_file_bounded_cancellable(
        &mut f4,
        Some(payload.len() as u64),
        1024 * 1024,
        None,
        "chunked.bin",
    )
    .expect("uncancelled chunked read must succeed");
    assert_eq!(read_back.len(), payload.len());
}

#[test]
fn m12_r4_p1_r3_07_posix_executable_mode_uses_owner_bit_matching_git_add() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-p1r307-mode", true);
        if platform::current_platform() == PlatformTarget::Windows {
            // Windows 固定返回 false (100644)
            repo.write_file("win.sh", b"#!/bin/sh\necho hi\n");
            let meta = fs::metadata(repo.path().join("win.sh")).expect("meta");
            assert!(!platform::is_git_executable_mode(&meta));
            return;
        }

        repo.git_ok(&["config", "core.filemode", "true"]);
        repo.write_file("group_exec_only.sh", b"#!/bin/sh\necho g\n");
        repo.write_file("owner_exec.sh", b"#!/bin/sh\necho u\n");
        repo.write_file("pure_010.sh", b"#!/bin/sh\necho 010\n");

        platform::set_file_mode(&repo.path().join("group_exec_only.sh"), 0o610)
            .expect("chmod 0610");
        platform::set_file_mode(&repo.path().join("owner_exec.sh"), 0o744).expect("chmod 0744");
        platform::set_file_mode(&repo.path().join("pure_010.sh"), 0o010).expect("chmod 0010");

        let meta_610 = fs::metadata(repo.path().join("group_exec_only.sh")).expect("meta 610");
        let meta_744 = fs::metadata(repo.path().join("owner_exec.sh")).expect("meta 744");
        let meta_010 = fs::metadata(repo.path().join("pure_010.sh")).expect("meta 010");

        assert!(
            !platform::is_git_executable_mode(&meta_610),
            "mode 0o610 (group exec only) must NOT be treated as Git 100755"
        );
        assert!(
            !platform::is_git_executable_mode(&meta_010),
            "mode 0o010 (group exec only) must NOT be treated as Git 100755"
        );
        assert!(
            platform::is_git_executable_mode(&meta_744),
            "mode 0o744 (owner exec bit set) must be treated as Git 100755"
        );
        // 还原 pure_010.sh 权限以便后续清理与扫描
        platform::set_file_mode(&repo.path().join("pure_010.sh"), 0o644).expect("restore 0644");

        // 打开仓库读取未跟踪文件 Diff，核对 new_mode 与常规 `git add` 后的 `ls-files --stage` 逐项一致
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p1r307-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff_610 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "group_exec_only.sh".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("diff 0610");
        assert_eq!(diff_610.new_mode.as_deref(), Some("100644"));

        let diff_744 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "owner_exec.sh".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("diff 0744");
        assert_eq!(diff_744.new_mode.as_deref(), Some("100755"));

        // 与真实 `git add` 产出的 `git ls-files --stage` 逐条解析并配对断言模式与路径（P2-R4-02）
        repo.git_ok(&["add", "group_exec_only.sh", "owner_exec.sh"]);
        let stage_out = String::from_utf8_lossy(
            &repo
                .git_raw(&["ls-files", "--stage", "--", "group_exec_only.sh", "owner_exec.sh"])
                .stdout,
        )
        .into_owned();
        let mut parsed_modes: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for line in stage_out.lines().filter(|l| !l.trim().is_empty()) {
            let (meta, path) = line
                .split_once('\t')
                .unwrap_or_else(|| panic!("invalid ls-files --stage line: {line}"));
            let mode = meta
                .split_whitespace()
                .next()
                .unwrap_or_else(|| panic!("missing mode in line: {line}"));
            parsed_modes.insert(path.to_string(), mode.to_string());
        }
        assert_eq!(
            parsed_modes.get("group_exec_only.sh").map(String::as_str),
            Some("100644"),
            "git add must record 0o610 as 100644, parsed: {parsed_modes:?}"
        );
        assert_eq!(
            parsed_modes.get("owner_exec.sh").map(String::as_str),
            Some("100755"),
            "git add must record 0o744 as 100755, parsed: {parsed_modes:?}"
        );
    });
}

#[test]
fn m12_r4_p0_04_p1_02_missing_anchor_chmod_and_symlink_target_change_rejected() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-p004-p102", true);
        repo.write_file("script.sh", b"echo base\n");
        repo.write_file("target_a.txt", b"A\n");
        repo.write_file("target_b.txt", b"B\n");
        repo.git_ok(&["add", "script.sh", "target_a.txt", "target_b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed anchor tests"]);

        repo.write_file("script.sh", b"echo dirty\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p004-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-p004-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 缺失已发布工作区指纹且未经按需准备 -> Discard 必须拒绝（绝不静默放行！）
        let probe_before_clear = probe_expected_targets(handle.worktree_root(), &["script.sh"]);
        handle.remove_published_worktree_target_for_test("script.sh");
        let err_missing_fp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["script.sh".to_string()],
                expected_targets: probe_before_clear,
                operation_id: "op-r4-missing-fp".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("missing published worktree fingerprint must be rejected");
        assert_eq!(err_missing_fp.code, AppErrorCode::StaleState);
        assert!(
            err_missing_fp.message.contains("缺少") || err_missing_fp.message.contains("指纹"),
            "expected missing baseline fingerprint message, got: {}",
            err_missing_fp.message
        );
        assert_eq!(repo.read_file("script.sh"), b"echo dirty\n");

        // 2. 缺失 Diff 来源锚点 -> apply_hunk 必须拒绝（绝不静默放行！）
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let diff1 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "script.sh".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff1");
        reader::clear_diff_source_anchors_for_repo_for_test(&snap1.repo_id);
        let err_missing_anchor = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "script.sh".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff1.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r4-missing-anchor".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("missing Diff source anchor must be rejected on apply_hunk");
        assert_eq!(err_missing_anchor.code, AppErrorCode::StaleState);
        assert!(
            err_missing_anchor.message.contains("锚点"),
            "expected missing diff anchor message, got: {}",
            err_missing_anchor.message
        );

        // 3. POSIX 确认后仅修改可执行位（chmod +x，字节内容完全未变）-> Discard 必须拒绝且保留可执行位！
        if platform::current_platform() != PlatformTarget::Windows {
            let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
            let prep_mode = prepare_discard_files(
                &handle,
                PrepareDiscardFilesRequest {
                    repo_id: snap2.repo_id.clone(),
                    paths: vec!["script.sh".to_string()],
                },
                None,
            )
            .await
            .expect("prepare before chmod");

            platform::set_file_mode(&repo.path().join("script.sh"), 0o755).expect("chmod +x");
            assert_eq!(
                handle.current_versions(),
                (prep_mode.state_version, prep_mode.index_version)
            );
            let err_chmod = discard_files_with_trash_target(
                &handle,
                DiscardFilesRequest {
                    repo_id: prep_mode.repo_id,
                    paths: vec!["script.sh".to_string()],
                    expected_targets: prep_mode.expected_targets,
                    operation_id: "op-r4-chmod-reject".to_string(),
                    expected_state_version: prep_mode.state_version,
                    expected_index_version: prep_mode.index_version,
                },
                TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
                None,
            )
            .await
            .expect_err("post-confirm chmod +x must be detected and rejected");
            assert_eq!(err_chmod.code, AppErrorCode::StaleState);
            let meta_after = fs::metadata(repo.path().join("script.sh")).expect("meta after");
            assert!(
                platform::is_git_executable_mode(&meta_after),
                "executable bit must remain intact after rejected Discard"
            );
            assert_eq!(repo.read_file("script.sh"), b"echo dirty\n");

            // 4. 确认后替换符号链接目标（link -> target_a 替换为 link -> target_b）-> Discard 必须拒绝且保留新符号链接！
            let link_path = repo.path().join("sym_item");
            assert!(
                try_create_test_file_symlink(&repo.path().join("target_a.txt"), &link_path, "sym_item->a"),
                "POSIX must create symlink"
            );
            let snap3 = handle.refresh_snapshot(None).await.expect("refresh snap3");
            let prep_sym = prepare_discard_files(
                &handle,
                PrepareDiscardFilesRequest {
                    repo_id: snap3.repo_id.clone(),
                    paths: vec!["sym_item".to_string()],
                },
                None,
            )
            .await
            .expect("prepare symlink");

            fs::remove_file(&link_path).expect("unlink old symlink");
            assert!(
                try_create_test_file_symlink(&repo.path().join("target_b.txt"), &link_path, "sym_item->b"),
                "POSIX must recreate symlink"
            );
            let err_sym = discard_files_with_trash_target(
                &handle,
                DiscardFilesRequest {
                    repo_id: prep_sym.repo_id,
                    paths: vec!["sym_item".to_string()],
                    expected_targets: prep_sym.expected_targets,
                    operation_id: "op-r4-symlink-swap-reject".to_string(),
                    expected_state_version: prep_sym.state_version,
                    expected_index_version: prep_sym.index_version,
                },
                TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
                None,
            )
            .await
            .expect_err("post-confirm symlink target swap must be rejected");
            assert_eq!(err_sym.code, AppErrorCode::StaleState);
            assert_eq!(
                fs::read_link(&link_path).expect("read preserved symlink"),
                repo.path().join("target_b.txt")
            );
        }
    });
}
