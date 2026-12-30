//! Wave 2A 第 2 轮 Hunk 定向回归测试（P0-01 / P0-02 / P1-01 / P1-02 / P1-03 / P1-09）

use super::*;
use crate::git::cli_writer::{apply_hunk_for_session, apply_hunk_with_before_spawn_hook};

/// 构造含重复上下文的 60 行样本（对应复审报告 P0-01 复现条件：
/// 位置 30 与位置 40 拥有完全一致的上下各 3 行上下文；前一块净增 10 行或净删 5 行）。
fn make_repeated_context_fixture(prior_added: i32) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut base_lines: Vec<String> = (1..=60).map(|i| format!("plain-{i:02}")).collect();
    // 在第 27..=33 行（目标行 30）与第 37..=43 行（干扰重复块 40）写入完全相同的上下文与锚点行
    let block = [
        "dup-ctx-before-1",
        "dup-ctx-before-2",
        "dup-ctx-before-3",
        "dup-anchor-line",
        "dup-ctx-after-1",
        "dup-ctx-after-2",
        "dup-ctx-after-3",
    ];
    for (offset, text) in block.iter().enumerate() {
        base_lines[26 + offset] = (*text).to_string();
        base_lines[36 + offset] = (*text).to_string();
    }

    // 同时构造“只改目标块（Hunk 1，位置 30）”的期望中间内容，以及“同时改 Hunk 0 + Hunk 1”的完整修改内容
    let mut only_hunk1_lines = base_lines.clone();
    only_hunk1_lines[29] = "dup-anchor-EDITED-AT-30".to_string();

    let mut full_mod_lines = only_hunk1_lines.clone();
    if prior_added > 0 {
        let mut inserted = Vec::new();
        for k in 1..=prior_added {
            inserted.push(format!("hunk0-inserted-{k:02}"));
        }
        // 在第 2 行后插入 prior_added 行（产生净增）
        full_mod_lines.splice(2..2, inserted);
    } else if prior_added < 0 {
        let remove_n = (-prior_added) as usize;
        // 删除第 3..(3+remove_n) 行（产生净删）
        full_mod_lines.drain(2..(2 + remove_n));
    }

    let join_lf = |lines: &[String]| -> Vec<u8> { format!("{}\n", lines.join("\n")).into_bytes() };
    (
        join_lf(&base_lines),
        join_lf(&only_hunk1_lines),
        join_lf(&full_mod_lines),
    )
}

#[test]
fn m12_r2_p0_01_repeated_context_stage_unstage_discard_only_touches_selected_hunk() {
    let rt = build_test_rt();
    rt.block_on(async {
        for (case_label, prior_delta) in [("prior-add-10", 10i32), ("prior-del-5", -5i32)] {
            let repo = TempGitRepo::new(&format!("turret-m12-p001-{case_label}"), true);
            let target = "repeated.txt";
            let (base_bytes, only_hunk1_bytes, full_mod_bytes) =
                make_repeated_context_fixture(prior_delta);

            repo.write_file(target, &base_bytes);
            repo.git_ok(&["add", target]);
            repo.git_ok(&["commit", "-m", "feat: seed repeated context fixture"]);
            repo.write_file(target, &full_mod_bytes);

            let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p001-data");
            let manager = repo.new_isolated_manager(data_dir.path());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");

            // 1. 正向 Stage 仅选中 Hunk 1（位置 30）；若未扣除 prior_delta 会错打到位置 40！
            let diff_u0 = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: target.to_string(),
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
            .expect("read unstaged diff");
            assert_eq!(diff_u0.hunk_count, 2, "{case_label}");

            let _snap1 = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Stage,
                    hunk_index: 1,
                    hunk_id: Some("hunk-1".to_string()),
                    source_fingerprint: diff_u0.source_fingerprint,
                    ignore_whitespace: false,
                    operation_id: format!("op-p001-stage-{case_label}"),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{case_label} stage hunk 1 failed: {e}"));

            assert_eq!(
                read_index_blob_bytes(&repo, target),
                only_hunk1_bytes,
                "{case_label}: forward Stage must modify ONLY line 30 and leave line 40 & hunk 0 intact"
            );
            assert_eq!(
                repo.read_file(target),
                full_mod_bytes,
                "{case_label}: worktree must remain unchanged after forward Stage"
            );

            // 2. 将整文件暂存后，反向 Unstage 仅撤回 Hunk 1（位置 30，在含 Hunk 0 的新侧中位于 30+delta）；
            //    若未加上 prior_delta 会错撤到重复块！
            repo.git_ok(&["add", target]);
            let snap_all_staged = handle
                .refresh_snapshot(None)
                .await
                .expect("refresh after stage all");
            let diff_s = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap_all_staged.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Staged,
                    ignore_whitespace: false,
                    state_version: snap_all_staged.state_version,
                    index_version: snap_all_staged.index_version,
                    request_id: None,
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read staged diff");
            assert_eq!(diff_s.hunk_count, 2, "{case_label}");

            let _snap_after_unstage = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap_all_staged.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Staged,
                    action: HunkAction::Unstage,
                    hunk_index: 1,
                    hunk_id: Some("hunk-1".to_string()),
                    source_fingerprint: diff_s.source_fingerprint,
                    ignore_whitespace: false,
                    operation_id: format!("op-p001-unstage-{case_label}"),
                    expected_state_version: snap_all_staged.state_version,
                    expected_index_version: snap_all_staged.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{case_label} unstage hunk 1 failed: {e}"));

            // 预期 Index 仅保留 Hunk 0 变更，而 Hunk 1（目标位置 30）已恢复为原始值，位置 40 未受破坏
            let expected_only_hunk0 = {
                let mut lines: Vec<String> = String::from_utf8(base_bytes.clone())
                    .unwrap()
                    .lines()
                    .map(ToString::to_string)
                    .collect();
                if prior_delta > 0 {
                    let ins: Vec<String> = (1..=prior_delta)
                        .map(|k| format!("hunk0-inserted-{k:02}"))
                        .collect();
                    lines.splice(2..2, ins);
                } else {
                    lines.drain(2..(2 + (-prior_delta) as usize));
                }
                format!("{}\n", lines.join("\n")).into_bytes()
            };
            assert_eq!(
                read_index_blob_bytes(&repo, target),
                expected_only_hunk0,
                "{case_label}: reverse Unstage must revert ONLY selected hunk 1 and preserve hunk 0"
            );

            // 3. 重置 Index 回 HEAD，再执行反向 Discard 仅丢弃工作区 Hunk 1，验证工作区仅保留 Hunk 0
            repo.git_ok(&["reset", "--", target]);
            let snap_before_discard = handle
                .refresh_snapshot(None)
                .await
                .expect("refresh before discard");
            let diff_d = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap_before_discard.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap_before_discard.state_version,
                    index_version: snap_before_discard.index_version,
                    request_id: None,
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read unstaged diff for discard");
            assert_eq!(diff_d.hunk_count, 2, "{case_label}");

            let _snap_after_discard = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap_before_discard.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Discard,
                    hunk_index: 1,
                    hunk_id: Some("hunk-1".to_string()),
                    source_fingerprint: diff_d.source_fingerprint,
                    ignore_whitespace: false,
                    operation_id: format!("op-p001-discard-{case_label}"),
                    expected_state_version: snap_before_discard.state_version,
                    expected_index_version: snap_before_discard.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{case_label} discard hunk 1 failed: {e}"));

            assert_eq!(
                repo.read_file(target),
                expected_only_hunk0,
                "{case_label}: reverse Discard must revert ONLY selected hunk 1 and keep hunk 0 intact"
            );
            assert_eq!(
                read_index_blob_bytes(&repo, target),
                base_bytes,
                "{case_label}: index must stay untouched after hunk Discard"
            );
        }
    });
}

#[test]
fn m12_r2_p0_02_git_add_intent_to_add_rejects_hunk_discard_and_preserves_file() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p002-ita-hunk", true);
        let ita_file = "intent_only.txt";
        repo.write_file(ita_file, b"unique worktree copy line1\nline2\n");
        repo.git_ok(&["add", "-N", ita_file]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p002-ita-hunk-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff_ita = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: ita_file.to_string(),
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
        .expect("read ITA unstaged diff");

        let err = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: ita_file.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ita.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p002-ita-discard".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("ITA hunk discard must be rejected to prevent bypassing trash");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            repo.read_file(ita_file),
            b"unique worktree copy line1\nline2\n",
            "ITA file unique worktree copy must survive completely intact"
        );
    });
}

#[test]
fn m12_r2_p1_01_diff_context_zero_config_still_anchors_middle_insert_at_line_3() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p101-ctx0", true);
        // 显式配置 diff.context=0（旧代码在此配置下会把第 3 行插入错误定位到第 61 行末尾）
        repo.git_ok(&["config", "--local", "diff.context", "0"]);

        let target = "lines60.txt";
        let base_lines: Vec<String> = (1..=60).map(|i| format!("row-{i:02}")).collect();
        let base_bytes = format!("{}\n", base_lines.join("\n")).into_bytes();
        repo.write_file(target, &base_bytes);
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: add 60 lines fixture"]);

        let mut mod_lines = base_lines.clone();
        mod_lines.insert(3, "INSERTED-AT-LINE-4".to_string());
        let mod_bytes = format!("{}\n", mod_lines.join("\n")).into_bytes();
        repo.write_file(target, &mod_bytes);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p101-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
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
        .expect("read diff with diff.context=0");

        let _snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p101-stage".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("stage middle insert under diff.context=0 must succeed");

        assert_eq!(
            read_index_blob_bytes(&repo, target),
            mod_bytes,
            "middle insert must land at exact line 4, never drifted to line 61 EOF"
        );
    });
}

#[test]
fn m12_r2_p1_02_pre_spawn_race_detects_raw_bytes_crlf_index_and_head_mutation() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p102-race", true);
        // 开启 core.autocrlf=true，专门测试 Git 行尾归一化掩盖工作区原始字节改动的场景
        repo.git_ok(&["config", "--local", "core.autocrlf", "true"]);
        let target = "race.txt";
        repo.write_file(target, b"line1\nline2\nline3\n");
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: seed race fixture"]);
        repo.write_file(target, b"line1\nLINE2\nline3\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p102-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // A. 来源校验与写临时补丁之后、启动 git apply 前，外部把工作区 LF 改写成 CRLF（autocrlf 下 diff 文本相同，但原始字节不同！）
        let diff0 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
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
        .expect("read diff0");

        let target_abs = repo.path().join(target);
        let err_wt = apply_hunk_with_before_spawn_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff0.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p102-wt-crlf".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            Some(Box::new(move || {
                fs::write(&target_abs, b"line1\r\nLINE2\r\nline3\r\n").expect("mutate to crlf");
            })),
        )
        .await
        .expect_err("pre-spawn worktree raw byte CRLF change must be rejected as StaleState");
        assert_eq!(err_wt.code, AppErrorCode::StaleState);
        assert_eq!(read_index_blob_bytes(&repo, target), b"line1\nline2\nline3\n");

        // B. 启动 git apply 紧邻前外部篡改 Index
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let diff1 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: target.to_string(),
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

        let repo_root_for_idx = repo.path().to_path_buf();
        let envs_for_idx = repo.isolated_git_envs();
        let env_state_for_idx = repo.env_state.clone();
        let err_idx = apply_hunk_with_before_spawn_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff1.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p102-idx-race".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            Some(Box::new(move || {
                fs::write(repo_root_for_idx.join("other_race.txt"), b"external\n")
                    .expect("write other");
                // P0-N01：统一通过隔离测试 Git 命令构造器剥离继承 GIT_* 并遵守平台进程策略
                let mut cmd = build_isolated_test_git_cmd(
                    &env_state_for_idx,
                    &repo_root_for_idx,
                    &["add", "other_race.txt"],
                    &envs_for_idx,
                );
                assert!(cmd.status().expect("git add").success());
            })),
        )
        .await
        .expect_err("pre-spawn external index change must be rejected as StaleState");
        assert_eq!(err_idx.code, AppErrorCode::StaleState);
        assert_eq!(read_index_blob_bytes(&repo, target), b"line1\nline2\nline3\n");

        // C. 启动 git apply 紧邻前外部推进 HEAD
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let diff2 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap2.state_version,
                index_version: snap2.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff2");

        let repo_root_for_head = repo.path().to_path_buf();
        let envs_for_head = repo.isolated_git_envs();
        let env_state_for_head = repo.env_state.clone();
        let err_head = apply_hunk_with_before_spawn_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff2.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p102-head-race".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
            Some(Box::new(move || {
                // P0-N01：统一通过隔离测试 Git 命令构造器剥离继承 GIT_* 并遵守平台进程策略
                let mut cmd = build_isolated_test_git_cmd(
                    &env_state_for_head,
                    &repo_root_for_head,
                    &["commit", "-m", "chore: external head advance in hook"],
                    &envs_for_head,
                );
                assert!(cmd.status().expect("git commit").success());
            })),
        )
        .await
        .expect_err("pre-spawn external HEAD advance must be rejected as StaleState");
        assert_eq!(err_head.code, AppErrorCode::StaleState);
        assert_eq!(read_index_blob_bytes(&repo, target), b"line1\nline2\nline3\n");
    });
}

#[test]
fn m12_r2_p1_03_untracked_hunk_stage_matches_git_add_crlf_and_rejects_clean_filter() {
    let rt = build_test_rt();
    rt.block_on(async {
        // Case 1: core.autocrlf=true 下未跟踪 CRLF 文件，Hunk Stage 写入的 Index blob 必须与常规 git add 一致（LF）
        let repo = TempGitRepo::new("turret-m12-p103-autocrlf", true);
        repo.git_ok(&["config", "--local", "core.autocrlf", "true"]);
        let ut_hunk = "ut_crlf_hunk.txt";
        let ut_ref = "ut_crlf_gitadd.txt";
        let crlf_content = b"alpha\r\nbeta\r\ngamma\r\n";
        repo.write_file(ut_hunk, crlf_content);
        repo.write_file(ut_ref, crlf_content);
        repo.git_ok(&["add", ut_ref]);
        let git_add_blob = read_index_blob_bytes(&repo, ut_ref);
        assert_eq!(git_add_blob, b"alpha\nbeta\ngamma\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p103-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff_ut = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: ut_hunk.to_string(),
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
        .expect("read untracked diff");

        let _snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: ut_hunk.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ut.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p103-stage-crlf".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("untracked hunk stage with autocrlf=true should succeed");
        assert_eq!(
            read_index_blob_bytes(&repo, ut_hunk),
            git_add_blob,
            "untracked hunk stage blob must match regular git add verbatim"
        );

        // Case 2: .gitattributes 配置自定义 clean filter -> 无法由单块补丁保证一致，必须拒绝局部操作
        repo.write_file(".gitattributes", b"*.filtered filter=customclean\n");
        repo.write_file("secret.filtered", b"raw payload\n");
        let snap2 = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh after gitattributes");
        let diff_filt = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "secret.filtered".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap2.state_version,
                index_version: snap2.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read filtered untracked diff");

        let err_filt = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "secret.filtered".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_filt.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p103-filter-reject".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect_err("untracked file with custom clean filter must reject partial hunk stage");
        assert_eq!(err_filt.code, AppErrorCode::InvalidInput);
        assert!(err_filt.message.contains("filter=customclean"));
    });
}

#[test]
fn m12_r2_p1_09_hunk_session_close_and_cancel_block_execution() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p109-hunk", true);
        let target = "cancel_hunk.txt";
        repo.write_file(target, b"a\nb\nc\n");
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: seed cancel hunk"]);
        repo.write_file(target, b"a\nB\nc\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p109-hunk-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff0 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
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
        .expect("read diff0");

        // 1. 启动前钩子触发取消 -> 必须中止且 Index 不变
        let cancel_token = CancellationToken::new();
        let cancel_for_hook = cancel_token.clone();
        let cancel_err = apply_hunk_with_before_spawn_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff0.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-p109-hunk-cancel".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            Some(&cancel_token),
            Some(Box::new(move || {
                cancel_for_hook.cancel();
            })),
        )
        .await
        .expect_err("cancelled hunk must abort before git apply");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert_eq!(read_index_blob_bytes(&repo, target), b"a\nb\nc\n");

        // 2. 捕获会话令牌后关仓，旧会话令牌调用 apply_hunk_for_session 必须立即拒绝
        let old_session = handle.session_token();
        let _ = manager.close_repo_session(&snap0.repo_id);
        let closed_err = apply_hunk_for_session(
            &handle,
            &old_session,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff0.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p109-hunk-closed".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("closed session token must block hunk write");
        assert_eq!(closed_err.code, AppErrorCode::StaleState);
        assert_eq!(read_index_blob_bytes(&repo, target), b"a\nb\nc\n");
    });
}

#[test]
fn m12_r2_p2_04_git_apply_failure_does_not_degrade_to_whole_file_overwrite() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p204-apply-fail", true);
        let target = "apply_fail.txt";
        repo.write_file(target, b"line1\nline2\nline3\n");
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: seed apply failure test"]);

        // 挑选一个尚未占用 .git/objects/<xx> 前缀目录的新内容，通过占位普通文件真实注入 git apply 写对象失败，
        // 验证失败如实上抛错误且绝不降级成整文件覆盖或破坏 Index/工作区
        let mut chosen_bytes: Option<Vec<u8>> = None;
        let mut chosen_prefix: Option<String> = None;
        for attempt in 0..64u32 {
            let candidate = format!("line1\nline2_fail_probe_{attempt}\nline3\n").into_bytes();
            let probe_file = repo.path().join(".git").join("p204_probe_tmp");
            fs::write(&probe_file, &candidate).expect("write hash probe");
            let out = repo.git_raw(&[
                "hash-object",
                "--no-filters",
                &probe_file.to_string_lossy(),
            ]);
            let _ = fs::remove_file(&probe_file);
            assert!(out.status.success(), "hash-object probe should succeed");
            let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let prefix = oid[..2].to_string();
            let obj_bucket = repo.path().join(".git").join("objects").join(&prefix);
            if !obj_bucket.exists() {
                chosen_bytes = Some(candidate);
                chosen_prefix = Some(prefix);
                break;
            }
        }
        let new_bytes = chosen_bytes.expect("must find unused git objects fanout prefix");
        let fanout_prefix = chosen_prefix.expect("fanout prefix");
        repo.write_file(target, &new_bytes);
        let blocker_bucket = repo.path().join(".git").join("objects").join(&fanout_prefix);
        fs::write(&blocker_bucket, b"blocker-file-for-git-apply-failure")
            .expect("place fanout blocker file");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p204-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff0 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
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
        .expect("read diff0");

        let err = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff0.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-p204-apply-fail".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("real git apply object-write failure must surface error");
        assert_eq!(err.code, AppErrorCode::GitCliFailed);
        assert_eq!(
            read_index_blob_bytes(&repo, target),
            b"line1\nline2\nline3\n",
            "index must remain unchanged without degrading to whole-file staging"
        );
        assert_eq!(
            repo.read_file(target),
            new_bytes,
            "worktree must remain untouched"
        );
    });
}
