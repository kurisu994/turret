//! M1.2 Wave 2A 后端定向回归测试：Hunk 局部写、写前来源指纹重验、文件 Discard（含隔离废纸篓成功与失败保留）与 Append `.gitignore`
//!
//! 严守 D0 测试隔离红线：独立临时根、受控隔离 Git 配置、隔离应用数据目录与隔离废纸篓目录，绝不触碰真实废纸篓或宿主配置，零新增平台 `#[cfg]`。

use super::*;
use crate::ipc::{
    AppendGitignoreRequest, ApplyHunkRequest, DiffBasis, DiffRequest, DiscardExpectedTarget,
    DiscardFileOutcomeKind, DiscardFilesRequest, DiscardTargetKind, HunkAction, IgnoreRuleMode,
};
use crate::platform::TrashTarget;
use crate::repo_manager::RepoHandle;

mod r2_discard;
mod r2_gitignore;
mod r2_hunk;
mod r3_discard_trash;
mod r3_gitignore_hunk;
mod r4_fixes;
mod r5_fixes;
mod r6_fixes;
mod r7_fixes;
mod r8_p0_fixes;
mod r8_p1_p2_fixes;
mod r9_fixes;
mod r10_fixes;

/// 采集多路径必填确认锚点列表（仅用于显式构造“绕过预览/伪造锚点”反向测试）
pub(super) fn probe_expected_targets(
    worktree_root: &Path,
    paths: &[&str],
) -> Vec<DiscardExpectedTarget> {
    paths
        .iter()
        .map(|p| {
            probe_discard_expected_target_sync(worktree_root, p)
                .unwrap_or_else(|e| panic!("probe_discard_expected_target_sync('{p}') failed: {e}"))
        })
        .collect()
}

/// 经正式 `prepare_discard_files` 链路预检并采集带合法 `preparationToken` 的确认锚点列表（P1-R6-01）
pub(super) async fn prepare_expected_targets(
    handle: &Arc<RepoHandle>,
    repo_id: &str,
    paths: &[&str],
) -> Vec<DiscardExpectedTarget> {
    prepare_discard_files(
        handle,
        crate::ipc::PrepareDiscardFilesRequest {
            repo_id: repo_id.to_string(),
            paths: paths.iter().map(|p| (*p).to_string()).collect(),
        },
        None,
    )
    .await
    .unwrap_or_else(|e| panic!("prepare_discard_files({paths:?}) failed: {e}"))
    .expected_targets
}

/// 创建测试用文件符号链接：仅在明确权限受限（如未开启开发者模式的 Windows）时显式打印环境不支持诊断，绝不静默跳过（P2-04）
pub(super) fn try_create_test_file_symlink(target: &Path, link: &Path, label: &str) -> bool {
    match platform::create_file_symlink_for_test(target, link) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("[M12-ENV-UNSUPPORTED] 创建文件符号链接 '{label}' 受宿主权限限制，已显式报告跳过: {err}");
            false
        }
        Err(err) => panic!("创建测试文件符号链接 '{label}' 失败: {err}"),
    }
}

/// 创建测试用目录符号链接或 Windows Junction：仅在明确权限受限时显式打印环境不支持诊断，绝不静默跳过（P2-04）
pub(super) fn try_create_test_dir_symlink(target_dir: &Path, link: &Path, label: &str) -> bool {
    match platform::create_dir_reparse_or_symlink_for_test(target_dir, link) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("[M12-ENV-UNSUPPORTED] 创建目录符号链接 '{label}' 受宿主权限限制，已显式报告跳过: {err}");
            false
        }
        Err(err) => panic!("创建测试目录符号链接 '{label}' 失败: {err}"),
    }
}

/// 通过真实 `git cat-file -p :<path>` 读取当前 Index blob 精确原始字节（只读探针自带 `GIT_OPTIONAL_LOCKS=0`）
pub(super) fn read_index_blob_bytes(repo: &TempGitRepo, path: &str) -> Vec<u8> {
    let spec = format!(":{path}");
    let out = repo.git_raw(&["cat-file", "-p", &spec]);
    assert!(
        out.status.success(),
        "git cat-file -p {spec} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// 构造带两个独立 Hunk 的文本样本（支持任意行尾与可选无末尾换行）
fn make_two_hunk_file_pair(eol: &[u8], no_newline_eof: bool) -> (Vec<u8>, Vec<u8>) {
    let mut base = Vec::new();
    let mut modified = Vec::new();
    for i in 1..=20 {
        let base_line = format!("line-{i:02}");
        let mod_line = match i {
            2 => "line-02-edited-hunk0".to_string(),
            18 => "line-18-edited-hunk1".to_string(),
            _ => base_line.clone(),
        };
        base.extend_from_slice(base_line.as_bytes());
        modified.extend_from_slice(mod_line.as_bytes());
        if i < 20 || !no_newline_eof {
            base.extend_from_slice(eol);
            modified.extend_from_slice(eol);
        }
    }
    (base, modified)
}

#[test]
fn m12_hunk_stage_unstage_discard_roundtrip_lf_crlf_and_no_newline() {
    let rt = build_test_rt();
    rt.block_on(async {
        for (case_name, eol, no_nl) in [
            ("lf-nl", &b"\n"[..], false),
            ("lf-nonl", &b"\n"[..], true),
            ("crlf-nl", &b"\r\n"[..], false),
            ("crlf-nonl", &b"\r\n"[..], true),
        ] {
            let repo = TempGitRepo::new(&format!("turret-m12-hunk-{case_name}"), true);
            let (base_bytes, mod_bytes) = make_two_hunk_file_pair(eol, no_nl);
            let target = "multi.txt";
            repo.write_file(target, &base_bytes);
            repo.git_ok(&["add", target]);
            repo.git_ok(&["commit", "-m", "feat: add multi hunk fixture"]);
            repo.write_file(target, &mod_bytes);

            let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-hunk-data");
            let manager = repo.new_isolated_manager(data_dir.path());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");

            // 1. 读取 Unstaged 原始 Diff 并仅 Stage Hunk 1（跳过 Hunk 0）
            let diff_unstaged = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap0.state_version,
                    index_version: snap0.index_version,
                    request_id: Some("req-diff-0".to_string()),
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read unstaged diff");
            assert_eq!(diff_unstaged.hunk_count, 2, "{case_name}");

            let snap1 = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Stage,
                    hunk_index: 1,
                    hunk_id: Some("hunk-1".to_string()),
                    source_fingerprint: diff_unstaged.source_fingerprint.clone(),
                    ignore_whitespace: false,
                    operation_id: format!("op-stage-h1-{case_name}"),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{case_name} stage hunk 1 failed: {e}"));

            // 核验：Index 仅含 Hunk 1，不含 Hunk 0；工作区两块均未丢；行尾与无尾换行字节精确匹配
            let expected_index_after_h1 = {
                let mut buf = Vec::new();
                for i in 1..=20 {
                    let s = if i == 18 {
                        "line-18-edited-hunk1".to_string()
                    } else {
                        format!("line-{i:02}")
                    };
                    buf.extend_from_slice(s.as_bytes());
                    if i < 20 || !no_nl {
                        buf.extend_from_slice(eol);
                    }
                }
                buf
            };
            assert_eq!(
                read_index_blob_bytes(&repo, target),
                expected_index_after_h1,
                "{case_name} index bytes after staging hunk 1"
            );
            assert_eq!(
                repo.read_file(target),
                mod_bytes,
                "{case_name} worktree bytes must remain untouched after staging hunk 1"
            );

            // 2. 读取 Staged Diff 并 Unstage Hunk 0（即刚才暂存的 Hunk 1）
            let diff_staged = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap1.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Staged,
                    ignore_whitespace: false,
                    state_version: snap1.state_version,
                    index_version: snap1.index_version,
                    request_id: Some("req-diff-1".to_string()),
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read staged diff");
            assert_eq!(diff_staged.hunk_count, 1, "{case_name}");

            let snap2 = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap1.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Staged,
                    action: HunkAction::Unstage,
                    hunk_index: 0,
                    hunk_id: Some("hunk-0".to_string()),
                    source_fingerprint: diff_staged.source_fingerprint.clone(),
                    ignore_whitespace: false,
                    operation_id: format!("op-unstage-h0-{case_name}"),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{case_name} unstage hunk 0 failed: {e}"));

            assert_eq!(
                read_index_blob_bytes(&repo, target),
                base_bytes,
                "{case_name} index bytes must return to base after unstage"
            );
            assert_eq!(
                repo.read_file(target),
                mod_bytes,
                "{case_name} worktree bytes must remain untouched after unstage"
            );

            // 3. 重新读 Unstaged Diff 并 Discard Hunk 1，确认工作区仅保留 Hunk 0 改动
            let diff_before_discard = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap2.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap2.state_version,
                    index_version: snap2.index_version,
                    request_id: Some("req-diff-2".to_string()),
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read unstaged diff before discard");
            assert_eq!(diff_before_discard.hunk_count, 2);

            let _snap3 = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap2.repo_id.clone(),
                    repo_path: target.to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Discard,
                    hunk_index: 1,
                    hunk_id: Some("hunk-1".to_string()),
                    source_fingerprint: diff_before_discard.source_fingerprint.clone(),
                    ignore_whitespace: false,
                    operation_id: format!("op-discard-h1-{case_name}"),
                    expected_state_version: snap2.state_version,
                    expected_index_version: snap2.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{case_name} discard hunk 1 failed: {e}"));

            let expected_worktree_after_discard = {
                let mut buf = Vec::new();
                for i in 1..=20 {
                    let s = if i == 2 {
                        "line-02-edited-hunk0".to_string()
                    } else {
                        format!("line-{i:02}")
                    };
                    buf.extend_from_slice(s.as_bytes());
                    if i < 20 || !no_nl {
                        buf.extend_from_slice(eol);
                    }
                }
                buf
            };
            assert_eq!(
                repo.read_file(target),
                expected_worktree_after_discard,
                "{case_name} worktree bytes must only revert hunk 1 and preserve hunk 0"
            );
            assert_eq!(
                read_index_blob_bytes(&repo, target),
                base_bytes,
                "{case_name} index bytes must stay unchanged after hunk discard"
            );
        }
    });
}

#[test]
fn m12_hunk_rejects_stale_same_length_edit_eol_change_delete_and_ignore_whitespace_fp() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-hunk-stale", true);
        let target = "stale.txt";
        repo.write_file(target, b"alpha\nbeta\ngamma\n");
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: seed stale test"]);
        repo.write_file(target, b"alpha\nBETA\ngamma\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-hunk-stale-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // A. 获取开启 ignoreWhitespace=true 的来源指纹，伪造 ignoreWhitespace=false 提交必须被后端拒绝
        let diff_ws = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: true,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: Some("req-ws".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read ws diff");

        let ws_fp_err = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ws.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-ws-spoof".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("ignore-whitespace source fingerprint must be rejected");
        assert_eq!(ws_fp_err.code, AppErrorCode::InvalidInput);
        assert!(ws_fp_err.message.contains("忽略空白"));

        // B. 刷新快照拿到正常原始 Diff 指纹，外部 IDE 同长度改写（"BETA" -> "ZETA"，长度完全不变）
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let diff_raw = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: Some("req-raw-1".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read raw diff 1");

        repo.write_file(target, b"alpha\nZETA\ngamma\n");
        let stale_same_len = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_raw.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-stale-same-len".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("same-length external edit must be rejected as stale");
        assert_eq!(stale_same_len.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(target),
            b"alpha\nZETA\ngamma\n",
            "external worktree edit must never be overwritten"
        );
        assert_eq!(
            read_index_blob_bytes(&repo, target),
            b"alpha\nbeta\ngamma\n",
            "index must stay unchanged on stale rejection"
        );

        // C. 外部换行变化（LF -> CRLF）必须拒写
        let snap2 = handle.latest_snapshot();
        let diff_raw2 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap2.state_version,
                index_version: snap2.index_version,
                request_id: Some("req-raw-2".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read raw diff 2");

        repo.write_file(target, b"alpha\r\nZETA\r\ngamma\r\n");
        let stale_eol = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_raw2.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-stale-eol".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect_err("EOL change must be rejected as stale");
        assert_eq!(stale_eol.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file(target), b"alpha\r\nZETA\r\ngamma\r\n");

        // D. 外部删除目标文件必须拒写
        let snap3 = handle.latest_snapshot();
        let diff_raw3 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap3.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap3.state_version,
                index_version: snap3.index_version,
                request_id: Some("req-raw-3".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read raw diff 3");

        fs::remove_file(repo.path().join(target)).expect("externally delete file");
        let stale_del = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap3.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_raw3.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-stale-del".to_string(),
                expected_state_version: snap3.state_version,
                expected_index_version: snap3.index_version,
            },
            None,
        )
        .await
        .expect_err("external deletion must be rejected as stale");
        assert_eq!(stale_del.code, AppErrorCode::StaleState);

        // E. 外部 Git 修改 Index 与 HEAD 均必须拒写返回 StaleState
        repo.write_file(target, b"alpha\nBETA\ngamma\n");
        let snap4 = handle.refresh_snapshot(None).await.expect("refresh snap4");
        let diff_raw4 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap4.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap4.state_version,
                index_version: snap4.index_version,
                request_id: Some("req-raw-4".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read raw diff 4");

        // 外部 Git 修改 Index（暂存另一个无关文件）
        repo.write_file("README.md", b"# External Index Change\n");
        repo.git_ok(&["add", "README.md"]);
        let stale_index = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap4.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_raw4.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-stale-external-index".to_string(),
                expected_state_version: snap4.state_version,
                expected_index_version: snap4.index_version,
            },
            None,
        )
        .await
        .expect_err("external git index mutation must be rejected as stale");
        assert_eq!(stale_index.code, AppErrorCode::StaleState);

        // 外部 Git 推进 HEAD（提交）
        let snap5 = handle.refresh_snapshot(None).await.expect("refresh snap5");
        let diff_raw5 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap5.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap5.state_version,
                index_version: snap5.index_version,
                request_id: Some("req-raw-5".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read raw diff 5");

        repo.git_ok(&["commit", "-m", "chore: external head advance"]);
        let stale_head = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap5.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_raw5.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-stale-external-head".to_string(),
                expected_state_version: snap5.state_version,
                expected_index_version: snap5.index_version,
            },
            None,
        )
        .await
        .expect_err("external git HEAD advance must be rejected as stale");
        assert_eq!(stale_head.code, AppErrorCode::StaleState);
    });
}

#[test]
fn m12_hunk_handles_chinese_spaced_path_and_untracked_file_policy() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-special-path", true);
        let special = "目录 空格/中文 文件.txt";
        repo.write_file(special, b"first\nsecond\n");
        repo.git_ok(&["add", special]);
        repo.git_ok(&["commit", "-m", "feat: add special path"]);
        repo.write_file(special, b"first-changed\nsecond\n");

        let untracked = "untracked_note.txt";
        repo.write_file(untracked, b"hello untracked\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-special-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 特殊中文空格路径 Hunk Stage 成功
        let diff_sp = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: special.to_string(),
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
        .expect("read special path diff");

        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: special.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_sp.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-special-stage".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("special path hunk stage should succeed");
        assert_eq!(
            read_index_blob_bytes(&repo, special),
            b"first-changed\nsecond\n"
        );

        // 2. 未跟踪文本文件禁止块级 Discard（防绕过废纸篓），允许块级 Stage
        let diff_ut = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: untracked.to_string(),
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
        .expect("read untracked diff");

        let discard_ut_err = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: untracked.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ut.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-ut-discard-reject".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("untracked hunk discard must be rejected");
        assert_eq!(discard_ut_err.code, AppErrorCode::InvalidInput);
        assert!(repo.path().join(untracked).exists());

        let snap2 = handle.latest_snapshot();
        let diff_ut2 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: untracked.to_string(),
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
        .expect("re-read untracked diff");

        let _snap3 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: untracked.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ut2.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-ut-stage".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect("untracked hunk stage should succeed");
        assert_eq!(
            read_index_blob_bytes(&repo, untracked),
            b"hello untracked\n"
        );
    });
}

#[test]
fn m12_discard_tracked_preserves_staged_and_untracked_uses_isolated_trash_safely() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-discard", true);
        // 1. 构造半选已跟踪文件（HEAD != Index != Worktree）与另一无关文件
        repo.write_file("tracked.txt", b"staged content\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.write_file("tracked.txt", b"staged content\nunstaged noise\n");
        repo.write_file("README.md", b"# Untouched other change\n");

        // 2. 构造未跟踪普通文件、未跟踪目录与仓内未跟踪符号链接
        repo.write_file("scratch.tmp", b"recoverable bytes\n");
        repo.write_file("temp_dir/nested.txt", b"nested content\n");
        let link_inside = repo.path().join("link_to_readme");
        let link_inside_created = try_create_test_file_symlink(
            &repo.path().join("README.md"),
            &link_inside,
            "link_to_readme",
        );

        // 3. 构造独立隔离废纸篓目录（严禁触碰宿主真实废纸篓）
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-isolated-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-discard-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let batch_expected = prepare_expected_targets(
            &handle,
            &snap0.repo_id,
            &["tracked.txt", "scratch.tmp", "temp_dir"],
        )
        .await;
        let resp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![
                    "tracked.txt".to_string(),
                    "scratch.tmp".to_string(),
                    "temp_dir".to_string(),
                ],
                expected_targets: batch_expected,
                operation_id: "op-discard-batch".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("discard batch should succeed");

        assert_eq!(resp.results.len(), 3);
        assert!(!resp.partial_failure);
        assert!(resp.pending_paths.is_empty());
        assert_eq!(
            resp.results[0].kind,
            DiscardFileOutcomeKind::RestoredTracked
        );
        assert_eq!(
            resp.results[1].kind,
            DiscardFileOutcomeKind::TrashedUntracked
        );
        assert_eq!(
            resp.results[2].kind,
            DiscardFileOutcomeKind::TrashedUntracked
        );

        // 已跟踪文件恢复至 Index 内容，保留 Staged 变更，其他文件不受影响
        assert_eq!(repo.read_file("tracked.txt"), b"staged content\n");
        assert_eq!(
            read_index_blob_bytes(&repo, "tracked.txt"),
            b"staged content\n"
        );
        assert_eq!(repo.read_file("README.md"), b"# Untouched other change\n");

        // 未跟踪文件与目录已移出工作区并可在隔离废纸篓中完整恢复
        assert!(!repo.path().join("scratch.tmp").exists());
        assert!(!repo.path().join("temp_dir").exists());
        let trashed_file = PathBuf::from(
            resp.results[1]
                .trashed_path
                .as_deref()
                .expect("trashed file path"),
        );
        assert_eq!(
            fs::read(&trashed_file).expect("read trashed file"),
            b"recoverable bytes\n"
        );
        let trashed_dir = PathBuf::from(
            resp.results[2]
                .trashed_path
                .as_deref()
                .expect("trashed dir path"),
        );
        assert_eq!(
            fs::read(trashed_dir.join("nested.txt")).expect("read trashed dir nested file"),
            b"nested content\n"
        );

        // P2-04：POSIX 下必须成功创建符号链接并执行断言，绝不静默跳过
        if platform::current_platform() != PlatformTarget::Windows {
            assert!(
                link_inside_created,
                "POSIX 环境必须成功创建仓内符号链接，不得静默跳过断言"
            );
        }
        if link_inside_created {
            let snap_link = handle.latest_snapshot();
            let link_expected =
                prepare_expected_targets(&handle, &snap_link.repo_id, &["link_to_readme"]).await;
            let link_resp = discard_files_with_trash_target(
                &handle,
                DiscardFilesRequest {
                    repo_id: snap_link.repo_id.clone(),
                    paths: vec!["link_to_readme".to_string()],
                    expected_targets: link_expected,
                    operation_id: "op-discard-link".to_string(),
                    expected_state_version: snap_link.state_version,
                    expected_index_version: snap_link.index_version,
                },
                TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
                None,
            )
            .await
            .expect("discard in-repo symlink should succeed");
            assert_eq!(
                link_resp.results[0].kind,
                DiscardFileOutcomeKind::TrashedUntracked
            );
            assert!(fs::symlink_metadata(&link_inside).is_err());
            assert_eq!(
                repo.read_file("README.md"),
                b"# Untouched other change\n",
                "trashing symlink must never touch target file"
            );
        }

        // 4. 废纸篓失败场景：将废纸篓目标指向一个普通文件（非目录），必须报错且原文件毫发无损、绝不永久删除
        repo.write_file("precious.txt", b"must survive trash failure\n");
        let broken_trash_target = trash_dir.path().join("not-a-dir.txt");
        fs::write(&broken_trash_target, b"blocker").expect("write blocker file");
        let snap_fail = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh before fail");
        let fail_expected =
            prepare_expected_targets(&handle, &snap_fail.repo_id, &["precious.txt"]).await;
        let fail_err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap_fail.repo_id.clone(),
                paths: vec!["precious.txt".to_string()],
                expected_targets: fail_expected,
                operation_id: "op-discard-trash-fail".to_string(),
                expected_state_version: snap_fail.state_version,
                expected_index_version: snap_fail.index_version,
            },
            TrashTarget::IsolatedDir(broken_trash_target),
            None,
        )
        .await
        .expect_err("broken trash target must fail without deleting file");
        assert_eq!(fail_err.code, AppErrorCode::IoError);
        assert_eq!(
            repo.read_file("precious.txt"),
            b"must survive trash failure\n",
            "source file must remain intact on trash failure (never permanently deleted)"
        );

        // 5. 指向仓库外部的符号链接必须拒绝
        let outside_dir = ExclusiveTempDir::new_or_panic("turret-m12-outside");
        let outside_secret = outside_dir.path().join("secret.txt");
        fs::write(&outside_secret, b"outside secret").expect("write outside secret");
        let escape_link = repo.path().join("escape_link");
        let escape_link_created =
            try_create_test_file_symlink(&outside_secret, &escape_link, "escape_link");
        if platform::current_platform() != PlatformTarget::Windows {
            assert!(
                escape_link_created,
                "POSIX 环境必须成功创建越界符号链接测试夹具，不得静默跳过断言"
            );
        }
        if escape_link_created {
            let snap_esc = handle.refresh_snapshot(None).await.expect("refresh escape");
            let esc_expected = vec![DiscardExpectedTarget {
                repo_path: "escape_link".to_string(),
                kind: DiscardTargetKind::Symlink,
                content_sha256: Some(format!("sha256:{}", "a".repeat(64))),
                byte_len: Some(16),
                identity_token: Some("1:0:1".to_string()),
                directory_entries: None,
                preparation_token: "prep-0123456789abcdef0123456789abcdef-1-1".to_string(),
            }];
            let esc_err = discard_files_with_trash_target(
                &handle,
                DiscardFilesRequest {
                    repo_id: snap_esc.repo_id.clone(),
                    paths: vec!["escape_link".to_string()],
                    expected_targets: esc_expected,
                    operation_id: "op-discard-escape".to_string(),
                    expected_state_version: snap_esc.state_version,
                    expected_index_version: snap_esc.index_version,
                },
                TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
                None,
            )
            .await
            .expect_err("escaping symlink must be rejected");
            assert_eq!(esc_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                fs::read(&outside_secret).expect("read outside secret"),
                b"outside secret"
            );
        }
    });
}

#[test]
fn m12_append_gitignore_handles_no_newline_crlf_dedup_escaping_tracked_and_symlink_safety() {
    // 纯规则生成与转义核验
    assert_eq!(
        build_gitignore_rule("logs/app.log", IgnoreRuleMode::ExactPath, false).unwrap(),
        "/logs/app.log"
    );
    assert_eq!(
        build_gitignore_rule("logs/app.log", IgnoreRuleMode::Extension, false).unwrap(),
        "*.log"
    );
    assert_eq!(
        build_gitignore_rule("logs/app.log", IgnoreRuleMode::Directory, false).unwrap(),
        "/logs/"
    );
    assert_eq!(
        build_gitignore_rule("dir/file [1]*?.txt ", IgnoreRuleMode::ExactPath, false).unwrap(),
        "/dir/file \\[1\\]\\*\\?.txt\\ "
    );

    // 无末尾换行与 CRLF 风格保持与去重
    let (res1, dup1) = append_rule_to_gitignore_bytes(b"*.tmp", "/logs/");
    assert!(!dup1);
    assert_eq!(res1, b"*.tmp\n/logs/\n");

    let (res2, dup2) = append_rule_to_gitignore_bytes(b"*.tmp\r\nbuild/\r\n", "/logs/");
    assert!(!dup2);
    assert_eq!(res2, b"*.tmp\r\nbuild/\r\n/logs/\r\n");

    let (res3, dup3) = append_rule_to_gitignore_bytes(b"*.tmp\r\n/logs/\r\n", "/logs/");
    assert!(dup3);
    assert_eq!(res3, b"*.tmp\r\n/logs/\r\n");

    // 真实隔离仓库全流程验证
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-gitignore", true);
        // 写入无末尾换行的现有 `.gitignore`（CRLF 风格测试随后再测）
        repo.write_file(".gitignore", b"existing.rule");
        repo.write_file("logs/debug.log", b"log line\n");
        repo.write_file("weird/#note![1].tmp", b"special chars\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-gitignore-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 已跟踪文件必须拒绝且不擅自 untrack、不改 `.gitignore`
        let tracked_err = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "tracked.txt".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/tracked.txt".to_string(),
                operation_id: "op-ignore-tracked".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("tracked file must not be appended to .gitignore");
        assert_eq!(tracked_err.code, AppErrorCode::InvalidInput);
        assert!(tracked_err.message.contains("追踪"));
        assert_eq!(repo.read_file(".gitignore"), b"existing.rule");
        assert_eq!(read_index_blob_bytes(&repo, "tracked.txt"), b"base line\n");

        // 2. 追加精确路径（原文件无末尾换行，先补换行再追加，不吞原行）
        let snap1 = handle.latest_snapshot();
        let r1 = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "weird/#note![1].tmp".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/weird/#note!\\[1\\].tmp".to_string(),
                operation_id: "op-ignore-exact".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("append exact path rule");
        assert!(!r1.already_present);
        assert_eq!(r1.rule, "/weird/#note!\\[1\\].tmp");
        assert_eq!(
            repo.read_file(".gitignore"),
            b"existing.rule\n/weird/#note!\\[1\\].tmp\n"
        );
        // 用真实 git check-ignore 核验规则被 Git 精准命中
        let chk = repo.git_raw(&["check-ignore", "--", "weird/#note![1].tmp"]);
        assert!(
            chk.status.success(),
            "git check-ignore must match escaped special path"
        );

        // 3. 重复追加同一规则：already_present = true，不重复写入
        let r_dup = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: r1.snapshot.repo_id.clone(),
                repo_path: "weird/#note![1].tmp".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/weird/#note!\\[1\\].tmp".to_string(),
                operation_id: "op-ignore-dup".to_string(),
                expected_state_version: r1.snapshot.state_version,
                expected_index_version: r1.snapshot.index_version,
            },
            None,
        )
        .await
        .expect("duplicate append should be idempotent");
        assert!(r_dup.already_present);
        assert_eq!(
            repo.read_file(".gitignore"),
            b"existing.rule\n/weird/#note!\\[1\\].tmp\n"
        );

        // 4. 追加目录与扩展名规则并用 git check-ignore 验证
        let r_dir = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: r_dup.snapshot.repo_id.clone(),
                repo_path: "logs/debug.log".to_string(),
                mode: IgnoreRuleMode::Directory,
                expected_is_directory: false,
                expected_rule: "/logs/".to_string(),
                operation_id: "op-ignore-dir".to_string(),
                expected_state_version: r_dup.snapshot.state_version,
                expected_index_version: r_dup.snapshot.index_version,
            },
            None,
        )
        .await
        .expect("append directory rule");
        assert_eq!(r_dir.rule, "/logs/");
        assert!(repo
            .git_raw(&["check-ignore", "--", "logs/debug.log"])
            .status
            .success());

        let r_ext = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: r_dir.snapshot.repo_id.clone(),
                repo_path: "logs/debug.log".to_string(),
                mode: IgnoreRuleMode::Extension,
                expected_is_directory: false,
                expected_rule: "*.log".to_string(),
                operation_id: "op-ignore-ext".to_string(),
                expected_state_version: r_dir.snapshot.state_version,
                expected_index_version: r_dir.snapshot.index_version,
            },
            None,
        )
        .await
        .expect("append extension rule");
        assert_eq!(r_ext.rule, "*.log");

        // 5. 路径穿越必须拒绝
        let trav_err = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: r_ext.snapshot.repo_id.clone(),
                repo_path: "../outside.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/outside.log".to_string(),
                operation_id: "op-ignore-trav".to_string(),
                expected_state_version: r_ext.snapshot.state_version,
                expected_index_version: r_ext.snapshot.index_version,
            },
            None,
        )
        .await
        .expect_err("path traversal must be rejected");
        assert_eq!(trav_err.code, AppErrorCode::InvalidInput);

        // 5b. 真实仓内 CRLF `.gitignore` 风格保持与零临时文件残留验证
        repo.write_file(".gitignore", b"dist/\r\ncoverage/");
        let snap_crlf = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh crlf gi");
        let r_crlf = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap_crlf.repo_id.clone(),
                repo_path: "logs/debug.log".to_string(),
                mode: IgnoreRuleMode::Extension,
                expected_is_directory: false,
                expected_rule: "*.log".to_string(),
                operation_id: "op-ignore-crlf".to_string(),
                expected_state_version: snap_crlf.state_version,
                expected_index_version: snap_crlf.index_version,
            },
            None,
        )
        .await
        .expect("append to CRLF .gitignore");
        assert!(!r_crlf.already_present);
        assert_eq!(
            repo.read_file(".gitignore"),
            b"dist/\r\ncoverage/\r\n*.log\r\n"
        );
        let leaked_tmp = fs::read_dir(repo.path())
            .expect("list repo root")
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".turret-gitignore-")
            });
        assert!(
            !leaked_tmp,
            "worktree must not contain any leftover temporary file"
        );

        // 6. `.gitignore` 为指向仓库外文件的符号链接时必须拒绝写入，绝不污染仓外目标
        let outside_dir = ExclusiveTempDir::new_or_panic("turret-m12-outside-gi");
        let outside_file = outside_dir.path().join("outside_target.txt");
        fs::write(&outside_file, b"keep-untouched\n").expect("write outside target");
        let gi_path = repo.path().join(".gitignore");
        fs::remove_file(&gi_path).expect("remove real .gitignore");
        let gi_link_created =
            try_create_test_file_symlink(&outside_file, &gi_path, ".gitignore->outside");
        if platform::current_platform() != PlatformTarget::Windows {
            assert!(
                gi_link_created,
                "POSIX 环境必须成功创建 .gitignore 符号链接测试夹具，不得静默跳过断言"
            );
        }
        if gi_link_created {
            let snap_sym = handle
                .refresh_snapshot(None)
                .await
                .expect("refresh symlink gi");
            let sym_err = append_gitignore(
                &handle,
                AppendGitignoreRequest {
                    repo_id: snap_sym.repo_id.clone(),
                    repo_path: "logs/debug.log".to_string(),
                    mode: IgnoreRuleMode::ExactPath,
                    expected_is_directory: false,
                    expected_rule: "/logs/debug.log".to_string(),
                    operation_id: "op-ignore-symlink".to_string(),
                    expected_state_version: snap_sym.state_version,
                    expected_index_version: snap_sym.index_version,
                },
                None,
            )
            .await
            .expect_err("symlink .gitignore must be rejected");
            assert_eq!(sym_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                fs::read(&outside_file).expect("read outside target"),
                b"keep-untouched\n",
                "outside symlink target must never be modified"
            );
        }
    });
}
