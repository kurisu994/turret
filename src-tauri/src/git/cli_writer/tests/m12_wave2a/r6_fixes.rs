//! Wave 2A 第 6 轮定点修复回归测试（覆盖全部 3 P0、11 P1、4 P2 项）
//!
//! 严守 D0 测试隔离红线：独立临时根、隔离 Git 配置与隔离废纸篓目录，绝不触碰真实 AppData 或真实系统废纸篓，零新增平台 `#[cfg]` 分支。

use super::*;
use crate::git::cli_writer::discard_guard::{
    normalize_ancestor_rel_key, PinnedAncestorDirPool, PinnedWorktreeAncestorChain,
};
use crate::ipc::PrepareDiscardFilesRequest;
use crate::platform::{self, PlatformTarget};
use std::io::ErrorKind;
use std::time::{Duration, Instant};

/// P0-R5-01：
/// 1. 过滤器名为 `unset`（`[filter "unset"]` + `a.txt filter=unset`）时，双 Hunk 局部撤销必须被拒绝，
///    且工作区完整原始字节（含 `LOCAL:` 行与第 2 个 Hunk）保持不变；同仓无属性普通文件对照仍正常成功；
/// 2. 旧式 `crlf=input` 场景（含 `\r\n` 行尾）必须被拒绝且完整原始字节不变；
/// 3. `text eol=crlf` 下含 `\r\r\n` 未选行场景必须被拒绝且完整原始字节不变；
/// 4. 无过滤器普通 LF 双 Hunk 对照必须成功且未选块不变。
#[test]
fn m12_r6_p0_01_tracked_hunk_discard_filter_unset_crlf_input_and_eol_crlf_rrcrlf() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. [filter "unset"] 同名过滤驱动场景 + 同仓无属性普通文件对照
        let repo = TempGitRepo::new("turret-m12-r6-p0-01-unset", true);
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        repo.git_ok(&["config", "--local", "filter.unset.clean", "sed '/^LOCAL:/d'"]);
        repo.git_ok(&["config", "--local", "filter.unset.smudge", "cat"]);
        repo.write_file(".gitattributes", b"a.txt filter=unset\n");

        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("line-{i:02}\n"));
        }
        repo.write_file("a.txt", base.as_bytes());
        repo.write_file("plain.txt", base.as_bytes());
        repo.git_ok(&["add", ".gitattributes", "a.txt", "plain.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed filter=unset and plain control"]);

        let mut modified = String::new();
        for i in 1..=20 {
            match i {
                2 => modified.push_str("line-02-hunk0-edited\n"),
                17 => {
                    modified.push_str("line-17\n");
                    modified.push_str("LOCAL:第二块附近绝不可被filter=unset删除的备注\n");
                }
                18 => modified.push_str("line-18-hunk1-edited\n"),
                _ => modified.push_str(&format!("line-{i:02}\n")),
            }
        }
        repo.write_file("a.txt", modified.as_bytes());
        repo.write_file("plain.txt", modified.as_bytes());

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p0-01-unset-data");
        let mgr = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = mgr
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open filter=unset repo");

        let diff_a = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: Some("req-r6-p0-01-unset-a".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff for filter=unset file");
        assert_eq!(diff_a.hunk_count, 2);

        let err_unset = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_a.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r6-p0-01-unset".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("filter=unset tracked hunk discard MUST be rejected");
        assert_eq!(
            err_unset.code,
            AppErrorCode::InvalidInput,
            "got: {}",
            err_unset.message
        );
        assert!(
            err_unset.message.contains("filter.unset") || err_unset.message.contains("过滤"),
            "error should explain filter.unset rejection, got: {}",
            err_unset.message
        );
        assert_eq!(
            repo.read_file("a.txt"),
            modified.as_bytes(),
            "worktree bytes including LOCAL: line and hunk 1 must remain byte-identical"
        );

        // 同仓无属性的普通 LF 双 Hunk 文件 `plain.txt`（check-attr 输出 unspecified，不命中 filter.unset.*）必须正常成功
        // （前一次拒绝后写调度器会执行恢复性重扫并递增 state_version，这里读取最新快照继续测试）
        let snap_plain = handle.refresh_snapshot(None).await.expect("refresh after unset reject");
        let diff_plain = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap_plain.repo_id.clone(),
                repo_path: "plain.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap_plain.state_version,
                index_version: snap_plain.index_version,
                request_id: Some("req-r6-p0-01-plain".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff for plain.txt");
        assert_eq!(diff_plain.hunk_count, 2);

        apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap_plain.repo_id.clone(),
                repo_path: "plain.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_plain.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r6-p0-01-plain".to_string(),
                expected_state_version: snap_plain.state_version,
                expected_index_version: snap_plain.index_version,
            },
            None,
        )
        .await
        .expect("plain LF file without filter must succeed hunk 0 discard");

        let mut expected_plain = String::new();
        for i in 1..=20 {
            match i {
                17 => {
                    expected_plain.push_str("line-17\n");
                    expected_plain.push_str("LOCAL:第二块附近绝不可被filter=unset删除的备注\n");
                }
                18 => expected_plain.push_str("line-18-hunk1-edited\n"),
                _ => expected_plain.push_str(&format!("line-{i:02}\n")),
            }
        }
        assert_eq!(
            repo.read_file("plain.txt"),
            expected_plain.as_bytes(),
            "plain control must revert only hunk 0 and preserve hunk 1"
        );

        // 2. 旧式 `crlf=input` 场景（含 `\r\n` 的未选行在往返后会丢失 `\r`）-> 必须拒绝且字节不变
        let crlf_repo = TempGitRepo::new("turret-m12-r6-p0-01-crlf-input", true);
        crlf_repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        crlf_repo.write_file(".gitattributes", b"legacy.txt crlf=input\n");
        let mut legacy_base = Vec::new();
        for i in 1..=20 {
            legacy_base.extend_from_slice(format!("line-{i:02}\n").as_bytes());
        }
        crlf_repo.write_file("legacy.txt", &legacy_base);
        crlf_repo.git_ok(&["add", ".gitattributes", "legacy.txt"]);
        crlf_repo.git_ok(&["commit", "-m", "feat: add crlf=input file"]);

        let mut legacy_mod = Vec::new();
        for i in 1..=20 {
            match i {
                2 => legacy_mod.extend_from_slice(b"line-02-edited\n"),
                18 => legacy_mod.extend_from_slice(b"line-18-unselected-crlf\r\n"),
                _ => legacy_mod.extend_from_slice(format!("line-{i:02}\n").as_bytes()),
            }
        }
        crlf_repo.write_file("legacy.txt", &legacy_mod);

        let crlf_data = ExclusiveTempDir::new_or_panic("turret-m12-r6-p0-01-crlf-data");
        let crlf_mgr = crlf_repo.new_isolated_manager(crlf_data.path());
        let (crlf_handle, crlf_snap) = crlf_mgr
            .open_repo_handle(crlf_repo.path(), None)
            .await
            .expect("open crlf=input repo");
        let crlf_diff = reader::read_file_diff_with_env(
            &crlf_handle,
            DiffRequest {
                repo_id: crlf_snap.repo_id.clone(),
                repo_path: "legacy.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: crlf_snap.state_version,
                index_version: crlf_snap.index_version,
                request_id: Some("req-r6-p0-01-crlf".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &crlf_repo.env_state,
        )
        .await
        .expect("read crlf=input diff");
        assert_eq!(crlf_diff.hunk_count, 2);

        let err_crlf = apply_hunk(
            &crlf_handle,
            ApplyHunkRequest {
                repo_id: crlf_snap.repo_id.clone(),
                repo_path: "legacy.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: crlf_diff.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r6-p0-01-crlf".to_string(),
                expected_state_version: crlf_snap.state_version,
                expected_index_version: crlf_snap.index_version,
            },
            None,
        )
        .await
        .expect_err("legacy crlf=input lossy roundtrip MUST be rejected");
        assert_eq!(err_crlf.code, AppErrorCode::InvalidInput);
        assert_eq!(crlf_repo.read_file("legacy.txt"), legacy_mod);

        // 3. `text eol=crlf` 下包含 `\r\r\n` 未选行：clean->smudge 往返会吞掉多余 `\r` -> 必须拒绝且字节不变
        let rrcrlf_repo = TempGitRepo::new("turret-m12-r6-p0-01-rrcrlf", true);
        rrcrlf_repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        rrcrlf_repo.write_file(".gitattributes", b"win.txt text eol=crlf\n");
        let mut win_base = Vec::new();
        for i in 1..=20 {
            win_base.extend_from_slice(format!("line-{i:02}\r\n").as_bytes());
        }
        rrcrlf_repo.write_file("win.txt", &win_base);
        rrcrlf_repo.git_ok(&["add", ".gitattributes", "win.txt"]);
        rrcrlf_repo.git_ok(&["commit", "-m", "feat: add text eol=crlf file"]);

        let mut win_mod = Vec::new();
        for i in 1..=20 {
            match i {
                2 => win_mod.extend_from_slice(b"line-02-edited\r\n"),
                18 => win_mod.extend_from_slice(b"line-18-keep-double-cr\r\r\n"),
                _ => win_mod.extend_from_slice(format!("line-{i:02}\r\n").as_bytes()),
            }
        }
        rrcrlf_repo.write_file("win.txt", &win_mod);

        let rrcrlf_data = ExclusiveTempDir::new_or_panic("turret-m12-r6-p0-01-rrcrlf-data");
        let rrcrlf_mgr = rrcrlf_repo.new_isolated_manager(rrcrlf_data.path());
        let (rrcrlf_handle, rrcrlf_snap) = rrcrlf_mgr
            .open_repo_handle(rrcrlf_repo.path(), None)
            .await
            .expect("open rrcrlf repo");
        let rrcrlf_diff = reader::read_file_diff_with_env(
            &rrcrlf_handle,
            DiffRequest {
                repo_id: rrcrlf_snap.repo_id.clone(),
                repo_path: "win.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: rrcrlf_snap.state_version,
                index_version: rrcrlf_snap.index_version,
                request_id: Some("req-r6-p0-01-rrcrlf".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &rrcrlf_repo.env_state,
        )
        .await
        .expect("read rrcrlf diff");
        assert_eq!(rrcrlf_diff.hunk_count, 2);

        let err_rrcrlf = apply_hunk(
            &rrcrlf_handle,
            ApplyHunkRequest {
                repo_id: rrcrlf_snap.repo_id.clone(),
                repo_path: "win.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: rrcrlf_diff.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r6-p0-01-rrcrlf".to_string(),
                expected_state_version: rrcrlf_snap.state_version,
                expected_index_version: rrcrlf_snap.index_version,
            },
            None,
        )
        .await
        .expect_err("text eol=crlf with \\r\\r\\n MUST be rejected");
        assert_eq!(err_rrcrlf.code, AppErrorCode::InvalidInput);
        assert_eq!(
            rrcrlf_repo.read_file("win.txt"),
            win_mod,
            "worktree bytes including \\r\\r\\n must remain untouched"
        );
    });
}

/// P0-R5-02：
/// 1. macOS 带用户 xattr 与非空资源分支的双 Hunk 局部撤销成功后，未选块及全部扩展属性/资源分支完整保留；
/// 2. 发布写入阶段发生 ENOSPC / EDQUOT 时，返回清晰中文错误，原文件完整字节（含未选 Hunk 2）与附属内容毫发无损，且无临时文件残留。
#[test]
fn m12_r6_p0_02_isolated_hunk_discard_preserves_xattrs_and_survives_enospc_edquot() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p0-02-isolated", true);
        let mut base = String::new();
        for i in 1..=30 {
            if (3..=10).contains(&i) {
                base.push_str(&format!("large-block-{i:02}-{}\n", "X".repeat(256)));
            } else {
                base.push_str(&format!("line-{i:02}\n"));
            }
        }
        repo.write_file("doc.txt", base.as_bytes());
        repo.git_ok(&["add", "doc.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add doc with large block"]);

        // 第 1 块删掉较大内容（反向撤销需要扩大文件），第 2 块保留未暂存编辑
        let mut modified = String::new();
        for i in 1..=30 {
            if (3..=10).contains(&i) {
                continue;
            } else if i == 26 {
                modified.push_str("line-26-unselected-precious-edit\n");
            } else {
                modified.push_str(&format!("line-{i:02}\n"));
            }
        }
        repo.write_file("doc.txt", modified.as_bytes());

        let doc_path = repo.path().join("doc.txt");
        let cur_plat = platform::current_platform();
        let mut expected_xattrs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        if cur_plat == PlatformTarget::MacOs {
            expected_xattrs.push((
                b"com.turret.hunk.note".to_vec(),
                b"macos-hunk-xattr-payload-2026".to_vec(),
            ));
            expected_xattrs.push((
                b"com.apple.ResourceFork".to_vec(),
                b"TURRET-HUNK-RSRC-FORK-9876543210".to_vec(),
            ));
        } else if cur_plat == PlatformTarget::Linux {
            expected_xattrs.push((
                b"user.turret.hunk".to_vec(),
                b"linux-hunk-xattr-payload".to_vec(),
            ));
        }
        let mut xattrs_seeded = false;
        if !expected_xattrs.is_empty() {
            let f = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&doc_path)
                .expect("open doc.txt to seed xattrs");
            match platform::apply_and_verify_file_xattrs(&f, &expected_xattrs) {
                Ok(()) => xattrs_seeded = true,
                Err(err) if err.kind() == ErrorKind::Unsupported => {
                    eprintln!("[M12-ENV-UNSUPPORTED] 临时文件系统不支持 xattr: {err}");
                }
                Err(err) => panic!("seed xattrs failed: {err}"),
            }
        }
        if cur_plat == PlatformTarget::MacOs {
            assert!(
                xattrs_seeded,
                "macOS APFS temp dir must support xattrs & ResourceFork"
            );
        }

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p0-02-data");
        let mgr = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = mgr
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff0 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "doc.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: Some("req-r6-p0-02-diff0".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff0");
        assert_eq!(diff0.hunk_count, 2);

        // 1. P2-R6-01：在底层 Write::write 真实部分写入 16 字节后注入 ENOSPC/EDQUOT，统一经过生产 copy_stream_cancellable 失败映射，
        //    验证原文件、未选第 2 块及 xattr 毫发无损，且已部分写入的临时文件被 RAII 守卫彻底清理
        let err_enospc = apply_hunk_with_publish_io_injector(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "doc.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff0.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r6-p0-02-enospc".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            Some(super::super::hunk_discard::HunkDiscardPublishIoInjector {
                fail_after_bytes: 16,
                make_error: Box::new(|| {
                    std::io::Error::new(
                        ErrorKind::WriteZero,
                        "ENOSPC / EDQUOT: no space or quota left on worktree volume",
                    )
                }),
            }),
        )
        .await
        .expect_err("publish ENOSPC/EDQUOT partial write failure MUST return IoError");
        assert_eq!(err_enospc.code, AppErrorCode::IoError);
        assert!(
            err_enospc.message.contains("已完整保留"),
            "error message must reassure original file preserved, got: {}",
            err_enospc.message
        );
        assert_eq!(
            repo.read_file("doc.txt"),
            modified.as_bytes(),
            "original file bytes including unselected hunk 2 must remain intact after ENOSPC"
        );
        for entry in fs::read_dir(repo.path()).expect("read repo root") {
            let name = entry.expect("entry").file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".turret-hunk-discard-"),
                "temp file must be cleaned up on ENOSPC failure, found: {name}"
            );
        }

        // 2. 正常执行 Hunk 0 局部撤销：刷新最新快照后读取 Diff 并执行 -> 成功且第 2 块与 macOS xattr/资源分支完整保留
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh after fail");
        let diff1 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "doc.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: Some("req-r6-p0-02-diff1".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff1");

        apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "doc.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff1.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r6-p0-02-ok".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("isolated hunk 0 discard with xattrs must succeed");

        let mut expected_after = String::new();
        for i in 1..=30 {
            if (3..=10).contains(&i) {
                expected_after.push_str(&format!("large-block-{i:02}-{}\n", "X".repeat(256)));
            } else if i == 26 {
                expected_after.push_str("line-26-unselected-precious-edit\n");
            } else {
                expected_after.push_str(&format!("line-{i:02}\n"));
            }
        }
        assert_eq!(
            repo.read_file("doc.txt"),
            expected_after.as_bytes(),
            "hunk 0 must be reverted while unselected hunk 2 stays intact"
        );

        if xattrs_seeded {
            let reopened = fs::File::open(&doc_path).expect("reopen doc.txt after hunk discard");
            let after_xattrs =
                platform::read_file_xattrs(&reopened).expect("read xattrs after hunk discard");
            for (k, v) in &expected_xattrs {
                assert!(
                    after_xattrs.iter().any(|(ak, av)| ak == k && av == v),
                    "expected xattr '{}' to survive hunk discard, actual={after_xattrs:?}",
                    String::from_utf8_lossy(k)
                );
            }
            if cur_plat == PlatformTarget::MacOs {
                let rsrc_after = fs::read(doc_path.join("..namedfork/rsrc"))
                    .expect("read macOS resource fork after hunk discard");
                assert_eq!(rsrc_after, b"TURRET-HUNK-RSRC-FORK-9876543210");
            }
        }
    });
}

/// P0-R5-03：预置同名备份文件（含旧 PID 复用样式与首候选撞名）时，独占备份槽位选择绝不覆盖已有文件，自动换名且已有文件字节完整保留；全部冲突时拒绝。
#[test]
fn m12_r6_p0_03_windows_backup_slot_never_overwrites_preexisting_file() {
    let dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p0-03-winbak");
    let pid_collide = format!(".turret-gitignore-bak-{}-1.tmp", std::process::id());
    let cand1 = ".turret-gitignore-bak-preexisting.tmp".to_string();
    let cand2 = format!(
        ".turret-gitignore-bak-{}.tmp",
        uuid::Uuid::new_v4().simple()
    );
    fs::write(dir.path().join(&pid_collide), b"PREVIOUS-PID-RECOVERY-COPY\n")
        .expect("seed old pid backup");
    fs::write(dir.path().join(&cand1), b"DO-NOT-OVERWRITE-BACKUP\n")
        .expect("seed colliding candidate 1");

    let pinned = platform::open_pinned_directory_nofollow(dir.path()).expect("pin dir");
    let (chosen_name, (chosen_info, chosen_file)) =
        platform::select_exclusive_backup_slot(vec![pid_collide.clone(), cand1.clone(), cand2.clone()], |cand| {
            pinned.create_child_file_exclusive_nofollow(cand)
        })
        .expect("must skip preexisting files and pick exclusive backup slot");
    assert_eq!(chosen_name, cand2);
    drop(chosen_file);
    let _ = pinned.unlink_child_if_identity_matches(&chosen_name, chosen_info.identity);

    assert_eq!(
        fs::read(dir.path().join(&pid_collide)).expect("read pid collide"),
        b"PREVIOUS-PID-RECOVERY-COPY\n"
    );
    assert_eq!(
        fs::read(dir.path().join(&cand1)).expect("read cand1"),
        b"DO-NOT-OVERWRITE-BACKUP\n"
    );
}

/// P1-R5-02：大小写不敏感卷上 Index 同时包含 `Dir/a.txt` 与 `dir/b.txt`，删除物理目录后同批恢复必须全部成功而不误报 `StaleState`；
/// 大小写敏感卷上祖先归一化键保持精确区分。
#[test]
fn m12_r6_p1_02_batch_restore_case_insensitive_rebuilt_parent_dir_succeeds() {
    // 1. 纯逻辑断言：大小写敏感卷与不敏感卷的祖先目录键归一化语义
    assert_eq!(
        normalize_ancestor_rel_key(Path::new("Dir"), false),
        normalize_ancestor_rel_key(Path::new("dir"), false)
    );
    assert_ne!(
        normalize_ancestor_rel_key(Path::new("Dir"), true),
        normalize_ancestor_rel_key(Path::new("dir"), true)
    );

    // 2. 真实临时仓实测：Index 同时含 `Dir/a.txt` 与 `dir/b.txt`
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p1-02-case-dir", true);
        let case_sensitive = platform::is_dir_case_sensitive(repo.path());

        let oid_a = {
            let p = repo.path().join("seed_a.tmp");
            fs::write(&p, b"alpha-from-Dir\n").expect("write seed a");
            let out = repo.git_ok(&["hash-object", "-w", "--", "seed_a.tmp"]);
            fs::remove_file(&p).expect("rm seed a");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let oid_b = {
            let p = repo.path().join("seed_b.tmp");
            fs::write(&p, b"beta-from-dir\n").expect("write seed b");
            let out = repo.git_ok(&["hash-object", "-w", "--", "seed_b.tmp"]);
            fs::remove_file(&p).expect("rm seed b");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        repo.git_ok(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{oid_a},Dir/a.txt"),
        ]);
        repo.git_ok(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{oid_b},dir/b.txt"),
        ]);
        repo.git_ok(&["commit", "-m", "feat: add Dir/a.txt and dir/b.txt"]);

        // 确保物理目录均已删除
        let _ = fs::remove_dir_all(repo.path().join("Dir"));
        let _ = fs::remove_dir_all(repo.path().join("dir"));
        assert!(!repo.path().join("Dir").exists());
        assert!(!repo.path().join("dir").exists());

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-02-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["Dir/a.txt".to_string(), "dir/b.txt".to_string()],
            },
        )
        .await
        .expect("prepare Dir/a.txt and dir/b.txt");
        assert_eq!(prepared.expected_targets.len(), 2);

        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared.repo_id,
                paths: vec!["Dir/a.txt".to_string(), "dir/b.txt".to_string()],
                expected_targets: prepared.expected_targets,
                operation_id: "op-r6-p1-02-case-restore".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect("batch restore of Dir/a.txt and dir/b.txt MUST succeed without false StaleState");
        assert!(
            !resp.partial_failure,
            "case_sensitive={case_sensitive}, resp={resp:?}"
        );
        assert_eq!(resp.results.len(), 2);
        assert_eq!(repo.read_file("Dir/a.txt"), b"alpha-from-Dir\n");
        assert_eq!(repo.read_file("dir/b.txt"), b"beta-from-dir\n");
    });
}

/// P1-R5-03：扫描表外的已修改文件预览后被 LRU 淘汰，外部修改其执行位并在相同版本重新预览；
/// 重放被淘汰的旧确认请求（及省略 preparationToken 的请求）必须被拒绝且后改权限不被覆盖，而新预览返回凭据可成功执行。
#[test]
fn m12_r6_p1_03_evicted_and_reprepared_discard_confirmation_cannot_be_replayed() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p1-03-gen", true);
        repo.write_file("a.txt", b"base-a\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed a.txt"]);

        repo.write_file("a.txt", b"edited-a\n");
        repo.write_file("u1.txt", b"untracked-1\n");
        repo.write_file("u2.txt", b"untracked-2\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-03-data");
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-03-trash");
        let mgr = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = mgr
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 清空已发布扫描表（模拟超 16,384 上限），并将按需准备表容量限制为 2
        handle.clear_published_worktree_targets_for_test();
        handle.set_prepared_worktree_target_cap_for_test(Some(2));

        // 1. 第 1 次预览 a.txt -> 获得旧凭据 prep1
        let prep1 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prep1 a.txt");
        let tok1 = prep1.expected_targets[0].preparation_token.clone();
        assert!(!tok1.is_empty(), "prep1 must carry preparation_token");

        // 2. 预览 u1.txt 与 u2.txt，将 a.txt 从容量为 2 的按需准备表中 LRU 淘汰
        let _ = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u1.txt".to_string(), "u2.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prep u1, u2 to evict a.txt");

        // 3. 在相同版本下修改 a.txt 的执行位（POSIX 0o755）并重新预览 -> 获得新凭据 prep2
        let a_path = repo.path().join("a.txt");
        if platform::current_platform() != PlatformTarget::Windows {
            platform::set_file_mode(&a_path, 0o755).expect("chmod +x a.txt");
        }
        let prep2 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prep2 a.txt after chmod");
        let tok2 = prep2.expected_targets[0].preparation_token.clone();
        assert!(!tok2.is_empty(), "prep2 must carry fresh preparation_token");
        assert_ne!(tok1, tok2, "new preview MUST mint a distinct preparation_token");
        assert_eq!(prep1.state_version, prep2.state_version);
        assert_eq!(prep1.index_version, prep2.index_version);

        // 4. 重放被淘汰的旧确认 prep1 -> 必须被 StaleState 拒绝，且后改的执行位与内容均保留！
        let replay_err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: prep1.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                expected_targets: prep1.expected_targets.clone(),
                operation_id: "op-r6-p1-03-replay-old".to_string(),
                expected_state_version: prep1.state_version,
                expected_index_version: prep1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("replaying evicted old confirmation MUST be rejected even after re-prepare");
        assert_eq!(replay_err.code, AppErrorCode::StaleState);
        assert!(
            replay_err.message.contains("准备凭据") || replay_err.message.contains("新预览"),
            "got: {}",
            replay_err.message
        );
        assert_eq!(repo.read_file("a.txt"), b"edited-a\n");
        if platform::current_platform() != PlatformTarget::Windows {
            let meta_after = fs::symlink_metadata(&a_path).expect("stat a.txt");
            assert!(
                platform::is_git_executable_mode(&meta_after),
                "executable bit modified after prep1 must NOT be clobbered"
            );
        }

        // 5. 刷新快照后重新模拟扫描表外按需预览，验证：
        //    (5a) 空 preparation_token 被入口契约校验以 InvalidInput 直接拒绝（P1-R7-01）；
        //    (5b) 格式合法但不匹配当前预览的伪造 preparation_token 在同版本下精准触发写层 StaleState 准备凭据拒绝
        let snap_strip = handle.refresh_snapshot(None).await.expect("refresh for strip check");
        handle.clear_published_worktree_targets_for_test();
        let prep_strip = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap_strip.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prep_strip a.txt");
        let mut stripped_targets = prep_strip.expected_targets.clone();
        stripped_targets[0].preparation_token = String::new();
        let strip_err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: prep_strip.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                expected_targets: stripped_targets,
                operation_id: "op-r6-p1-03-stripped".to_string(),
                expected_state_version: prep_strip.state_version,
                expected_index_version: prep_strip.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("empty preparation_token MUST be rejected by required contract validation");
        assert_eq!(strip_err.code, AppErrorCode::InvalidInput);
        assert!(
            strip_err.message.contains("preparationToken"),
            "empty preparation_token must fail specifically on preparationToken validation, got: {}",
            strip_err.message
        );

        let mut forged_tok_targets = prep_strip.expected_targets.clone();
        forged_tok_targets[0].preparation_token =
            "prep-ffffffffffffffffffffffffffffffff-1-1".to_string();
        let forged_tok_err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: prep_strip.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                expected_targets: forged_tok_targets,
                operation_id: "op-r6-p1-03-forged-tok".to_string(),
                expected_state_version: prep_strip.state_version,
                expected_index_version: prep_strip.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("unregistered preparation_token for prepared baseline MUST be rejected");
        assert_eq!(forged_tok_err.code, AppErrorCode::StaleState);
        assert!(
            forged_tok_err.message.contains("准备凭据")
                || forged_tok_err.message.contains("新预览"),
            "forged preparation_token must fail specifically on token check, got: {}",
            forged_tok_err.message
        );

        // 6. 刷新快照重新预览并使用最新预览返回的凭据执行 -> 成功恢复为 Index 内容
        let snap_ok = handle.refresh_snapshot(None).await.expect("refresh for fresh ok");
        handle.clear_published_worktree_targets_for_test();
        let prep_ok = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap_ok.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prep_ok a.txt");
        let ok_resp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: prep_ok.repo_id,
                paths: vec!["a.txt".to_string()],
                expected_targets: prep_ok.expected_targets,
                operation_id: "op-r6-p1-03-fresh-ok".to_string(),
                expected_state_version: prep_ok.state_version,
                expected_index_version: prep_ok.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("fresh preview confirmation MUST succeed");
        assert!(!ok_resp.partial_failure);
        assert_eq!(repo.read_file("a.txt"), b"base-a\n");
    });
}

/// P1-R5-04 / P2-R6-01：已跟踪文件物理身份查询遇到 `PermissionDenied` 等读取错误时，绝不静默跳过并放行指向同一物理节点的未跟踪目录硬链接
/// （全平台通过共用生产 `build_tracked_physical_identities_with` 必跑权限失败阻断分支，并在非特权 POSIX 上叠加真实 `chmod 000` 端到端验证）。
#[test]
fn m12_r6_p1_04_identity_index_read_error_blocks_hardlink_collision_bypass() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p1-04-perm", true);
        repo.write_file("locked/secret.txt", b"TRACKED-SECRET\n");
        repo.git_ok(&["add", "locked/secret.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add tracked secret"]);

        // 1. 全平台必跑（含 Windows 与 root 环境）：直接调用生产 `build_tracked_physical_identities_with` 注入真实 PermissionDenied，
        //    证明非 NotFound/NotADirectory 错误绝对 fail-closed 阻断（而非静默跳过）
        {
            let mut synthetic_view = super::super::discard_index::DiscardAuthoritativeView::default();
            synthetic_view.stage0_entries.insert(
                b"locked/secret.txt".to_vec(),
                (0o100644, "1111111111111111111111111111111111111111".to_string()),
            );
            synthetic_view.dir_prefixes.insert(b"locked".to_vec());
            let err_msg = synthetic_view
                .build_tracked_physical_identities_with(repo.path(), |p| {
                    if p.ends_with("secret.txt") {
                        Err(std::io::Error::new(
                            ErrorKind::PermissionDenied,
                            "simulated EACCES on locked/secret.txt",
                        ))
                    } else {
                        platform::symlink_file_identity(p)
                    }
                })
                .expect_err("PermissionDenied from identity probe MUST fail closed on every host");
            assert!(
                err_msg.contains("底层物理节点身份失败"),
                "expected identity read failure diagnostic, got: {err_msg}"
            );
        }

        if platform::current_platform() == PlatformTarget::Windows {
            return;
        }

        // 2. POSIX 真实 `chmod 000` 端到端验证：在未跟踪目录中建立指向已跟踪文件的真实硬链接
        fs::create_dir(repo.path().join("ut")).expect("create ut dir");
        fs::hard_link(
            repo.path().join("locked/secret.txt"),
            repo.path().join("ut/hardlink.txt"),
        )
        .expect("create hardlink to tracked file");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-04-data");
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-04-trash");
        let mgr = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = mgr
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let expected_ut = probe_expected_targets(handle.worktree_root(), &["ut"]);

        // RAII 恢复目录权限，确保异常退出也不影响临时目录清理
        struct RestoreLockedDir(PathBuf);
        impl Drop for RestoreLockedDir {
            fn drop(&mut self) {
                let _ = platform::set_file_mode(&self.0, 0o755);
            }
        }
        let locked_dir = repo.path().join("locked");
        let _restore = RestoreLockedDir(locked_dir.clone());
        platform::set_file_mode(&locked_dir, 0o000).expect("chmod 000 locked");

        // 确认非 root 用户确实触发 PermissionDenied（若以 root 运行仅跳过真实 OS chmod 000 部分，上述生产路径断言已完成）
        if fs::symlink_metadata(locked_dir.join("secret.txt")).is_ok() {
            return;
        }

        let err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["ut".to_string()],
                expected_targets: expected_ut,
                operation_id: "op-r6-p1-04-perm-block".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("PermissionDenied while indexing tracked identities MUST fail closed");
        assert_eq!(
            err.code,
            AppErrorCode::IoError,
            "unexpected error code: {:?}, msg: {}",
            err.code,
            err.message
        );
        assert!(
            err.message.contains("底层物理节点身份"),
            "rejection MUST come from tracked_physical_identities fail-closed check, got: {}",
            err.message
        );
        assert!(
            repo.path().join("ut/hardlink.txt").exists(),
            "untracked dir containing hardlink to unreadable tracked file must NOT be trashed"
        );
        drop(_restore);
        assert_eq!(repo.read_file("locked/secret.txt"), b"TRACKED-SECRET\n");
    });
}

/// P1-R5-05：POSIX 上合法的反斜杠文件名 `\draft.txt` 与单子目录名 `cache\..\empty` 必须完整通过正式 IPC 往返（准备 -> 丢弃 -> 忽略）。
#[test]
fn m12_r6_p1_05_posix_backslash_filenames_complete_formal_ipc_roundtrip() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX 字面反斜杠文件名往返测试仅在 POSIX 宿主执行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p1-05-posix-bs", true);
        repo.write_file("\\draft.txt", b"leading-backslash-draft\n");
        repo.write_file("\\keep-ignore.txt", b"leading-backslash-ignore\n");
        fs::create_dir_all(repo.path().join("u").join("cache\\..\\empty"))
            .expect("create literal cache\\..\\empty subdir");
        fs::write(repo.path().join("u/a.txt"), b"normal-child\n").expect("write u/a.txt");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-05-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        // 1. 正式 IPC 准备并执行 Discard：同时涵盖 `\draft.txt` 与含子目录 `u/cache\..\empty` 的目录 `u`
        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["\\draft.txt".to_string(), "u".to_string()],
            },
        )
        .await
        .expect("POSIX formal IPC prepare must accept \\draft.txt and dir containing cache\\..\\empty");
        let u_target = prepared
            .expected_targets
            .iter()
            .find(|t| t.repo_path == "u")
            .expect("target u");
        assert!(
            u_target
                .directory_entries
                .as_ref()
                .expect("dir entries")
                .iter()
                .any(|e| e == "u/cache\\..\\empty"),
            "prepared directoryEntries must preserve literal u/cache\\..\\empty"
        );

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
                operation_id: "op-r6-p1-05-posix-discard".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect("POSIX formal IPC discard must succeed for \\draft.txt and u/cache\\..\\empty");
        assert!(!discard_resp.partial_failure);
        #[allow(clippy::join_absolute_paths)]
        let deleted_backslash_path = repo.path().join("\\draft.txt");
        assert!(!deleted_backslash_path.exists());
        assert!(!repo.path().join("u").exists());

        // 2. 正式 IPC AppendGitignore 对 `\keep-ignore.txt` 同样成功
        let expected_rule = build_gitignore_rule("\\keep-ignore.txt", IgnoreRuleMode::ExactPath, false)
            .expect("build rule for \\keep-ignore.txt");
        let ignore_resp = crate::commands::repo_append_gitignore_in_state(
            &state,
            AppendGitignoreRequest {
                repo_id: discard_resp.snapshot.repo_id.clone(),
                repo_path: "\\keep-ignore.txt".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: expected_rule.clone(),
                operation_id: "op-r6-p1-05-posix-ignore".to_string(),
                expected_state_version: discard_resp.snapshot.state_version,
                expected_index_version: discard_resp.snapshot.index_version,
            },
        )
        .await
        .expect("POSIX formal IPC append_gitignore must succeed for \\keep-ignore.txt");
        assert_eq!(ignore_resp.rule, expected_rule);
    });
}

/// P1-R5-06：`GetFileType` 返回 `FILE_TYPE_UNKNOWN` 且 `last_error != 0`（含 `ERROR_ACCESS_DENIED=5`、`ERROR_INVALID_PARAMETER=87`）时，
/// 保留为 `QueryIoError` 并经生产控制流输出 `SWAP_VERIFY_IO_ERROR`，绝不误转为 `PresentMismatch` / `Ok(false)` 触发错误反向替换回滚。
#[test]
fn m12_r6_p1_06_windows_getfiletype_io_error_does_not_trigger_rollback() {
    let target = PathBuf::from("C:/repo/.gitignore");
    let backup = PathBuf::from("C:/repo/.turret-gitignore-bak-abc.tmp");

    for os_err in [5u32, 87u32, 32u32] {
        let check = platform::classify_win_file_type(platform::WIN_FILE_TYPE_UNKNOWN, os_err);
        assert_eq!(check, platform::WinFileTypeCheck::QueryIoError(os_err));

        let mut rollback_invoked = false;
        let mut cleanup_invoked = false;
        let res = platform::execute_windows_post_swap_verification(
            &target,
            &backup,
            || {
                match check {
                    platform::WinFileTypeCheck::QueryIoError(code) => Err(std::io::Error::other(
                        format!("Win32 GetFileType query failed (os error {code})"),
                    )),
                    platform::WinFileTypeCheck::Disk => Ok(true),
                    platform::WinFileTypeCheck::NonDisk(_) => Ok(false),
                }
            },
            || Ok(true),
            || {
                cleanup_invoked = true;
                Ok(())
            },
            || {
                rollback_invoked = true;
                Ok(None)
            },
            |_| {
                (
                    platform::WinPathVerifyOutcome::Matched,
                    platform::WinPathVerifyOutcome::Matched,
                    None,
                )
            },
        );
        let err = res.expect_err("GetFileType query error must fail closed without rollback");
        assert!(err.to_string().contains("SWAP_VERIFY_IO_ERROR"));
        assert!(
            !rollback_invoked,
            "os error {os_err} from GetFileType MUST NOT trigger rollback ReplaceFileW"
        );
        assert!(
            !cleanup_invoked,
            "os error {os_err} from GetFileType MUST NOT delete backup"
        );
    }
}

/// P1-R5-07：Hunk 操作首次执行的 `git status` 运行中触发取消令牌，必须快速中止并返回 `AppErrorCode::Cancelled`（绝不等待超时返回 `GitCliFailed`）。
#[test]
fn m12_r6_p1_07_hunk_initial_git_status_is_cancellable() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p1-07-status-cancel", true);
        let (base_bytes, mod_bytes) = make_two_hunk_file_pair(b"\n", false);
        repo.write_file("a.txt", &base_bytes);
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add a.txt"]);
        repo.write_file("a.txt", &mod_bytes);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-07-data");
        let real_mgr = repo.new_isolated_manager(data_dir.path());
        let (real_handle, snap0) = real_mgr
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo with real git");
        let diff0 = reader::read_file_diff_with_env(
            &real_handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: Some("req-r6-p1-07-diff".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff with real git");
        drop(real_handle);
        drop(real_mgr);

        // 安装阻塞于 `status` 子命令的跨平台 Git 包装器
        let wrap_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-07-wrap");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let wrap_bin = wrap_dir.path().join(if is_windows { "git.exe" } else { "git" });
        fs::write(&wrap_bin, r5_fixes::build_cross_platform_pausing_git_wrapper_bytes())
            .expect("write pausing git wrapper");
        platform::set_executable_permissions(&wrap_bin).expect("chmod +x wrapper");

        let real_git = repo.env_state.resolve_git_program(None);
        let ready_file = wrap_dir.path().join("status_paused.ready");
        // 先让 open_repo_handle 顺利完成（暂设一个不会命中的触发参数），打开后再切换为 `status`
        let cfg_path = wrap_dir.path().join("git_pause.cfg");
        fs::write(
            &cfg_path,
            format!("{real_git}\n__never_hit__\n{}\n", ready_file.display()),
        )
        .expect("write initial cfg");

        let wrap_env = EnvFixState::with_prepended_path_for_test(wrap_dir.path().to_path_buf());
        let data_dir2 = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-07-data2");
        let wrap_mgr = RepoManager::new_with_data_dir(wrap_env.clone(), data_dir2.path());
        wrap_mgr.set_git_env_overrides(repo.isolated_git_envs());
        let (wrap_handle, wrap_snap) = wrap_mgr
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo with wrapper");
        let diff_wrap = reader::read_file_diff_with_env(
            &wrap_handle,
            DiffRequest {
                repo_id: wrap_snap.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: wrap_snap.state_version,
                index_version: wrap_snap.index_version,
                request_id: Some("req-r6-p1-07-diff-wrap".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &wrap_env,
        )
        .await
        .expect("read diff via wrapper");
        let _ = diff0;

        // 切换包装器为阻塞首次 `status`
        fs::write(
            &cfg_path,
            format!("{real_git}\nstatus\n{}\n", ready_file.display()),
        )
        .expect("arm status pause cfg");

        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        let ready_poll = ready_file.clone();
        let trigger_task = tokio::spawn(async move {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if ready_poll.exists() {
                    cancel_trigger.cancel();
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            cancel_trigger.cancel();
            false
        });

        let started = Instant::now();
        let err = apply_hunk(
            &wrap_handle,
            ApplyHunkRequest {
                repo_id: wrap_snap.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_wrap.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r6-p1-07-cancel-status".to_string(),
                expected_state_version: wrap_snap.state_version,
                expected_index_version: wrap_snap.index_version,
            },
            Some(&cancel),
        )
        .await
        .expect_err("cancelling during initial git status MUST abort");
        let elapsed = started.elapsed();
        let saw_ready = trigger_task.await.expect("join trigger task");
        assert!(
            saw_ready,
            "wrapper must have genuinely paused inside initial git status"
        );
        assert_eq!(
            err.code,
            AppErrorCode::Cancelled,
            "initial git status cancel must return Cancelled (not GitCliFailed), got: {:?}",
            err
        );
        assert!(
            elapsed < Duration::from_secs(8),
            "cancellation must return promptly instead of waiting for timeout, elapsed={elapsed:?}"
        );
        assert_eq!(repo.read_file("a.txt"), mod_bytes);
    });
}

/// P1-R5-08：`core.autocrlf` 为 `0`/`no`/`off`/`false` 等合法 Git 布尔假写法时，普通 LF 双 Hunk 文件单块 Discard 必须全部正常放行；
/// 为 `1`/`yes`/`on` 等合法布尔真写法时正确识别为 `true` 语义。
#[test]
fn m12_r6_p1_08_core_autocrlf_boolean_aliases_allow_plain_lf_hunk_discard() {
    let rt = build_test_rt();
    rt.block_on(async {
        let (base_bytes, mod_bytes) = make_two_hunk_file_pair(b"\n", false);

        for falsy_val in ["0", "no", "off", "false"] {
            let repo = TempGitRepo::new(&format!("turret-m12-r6-p1-08-{falsy_val}"), true);
            repo.git_ok(&["config", "--local", "core.autocrlf", falsy_val]);
            repo.write_file("a.txt", &base_bytes);
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: seed plain LF"]);
            repo.write_file("a.txt", &mod_bytes);

            let data_dir =
                ExclusiveTempDir::new_or_panic(&format!("turret-m12-r6-p1-08-{falsy_val}-data"));
            let mgr = repo.new_isolated_manager(data_dir.path());
            let (handle, snap0) = mgr
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");
            let diff = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: "a.txt".to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap0.state_version,
                    index_version: snap0.index_version,
                    request_id: Some(format!("req-r6-p1-08-{falsy_val}")),
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read diff");
            assert_eq!(diff.hunk_count, 2);

            apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: "a.txt".to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Discard,
                    hunk_index: 0,
                    hunk_id: Some("hunk-0".to_string()),
                    source_fingerprint: diff.source_fingerprint,
                    ignore_whitespace: false,
                    operation_id: format!("op-r6-p1-08-{falsy_val}"),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| {
                panic!("core.autocrlf={falsy_val} must allow plain LF hunk discard, got: {e:?}")
            });
            // P2-R6-01：逐字节核对精确期望结果（仅第 1 块恢复为基准，第 2 块与其余行逐字节保留）及真实 Index blob 不变
            let mut expected_after_hunk0 = Vec::new();
            for i in 1..=20 {
                let line = if i == 18 {
                    "line-18-edited-hunk1\n".to_string()
                } else {
                    format!("line-{i:02}\n")
                };
                expected_after_hunk0.extend_from_slice(line.as_bytes());
            }
            assert_eq!(
                repo.read_file("a.txt"),
                expected_after_hunk0,
                "exact byte-for-byte output must revert hunk 0 and preserve hunk 1 for core.autocrlf={falsy_val}"
            );
            assert_eq!(
                read_index_blob_bytes(&repo, "a.txt"),
                base_bytes,
                "index blob must remain untouched after hunk discard for core.autocrlf={falsy_val}"
            );
        }

        // 真值别名 `1` / `yes` / `on`：纯 LF 文件在 autocrlf=true 下 smudge 会转 CRLF 改写未选行，应识别为真并拒绝保护未选内容
        for truthy_val in ["1", "yes", "on"] {
            let repo = TempGitRepo::new(&format!("turret-m12-r6-p1-08-true-{truthy_val}"), true);
            repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
            repo.write_file("a.txt", &base_bytes);
            repo.git_ok(&["add", "a.txt"]);
            repo.git_ok(&["commit", "-m", "feat: seed LF before truthy autocrlf"]);
            repo.git_ok(&["config", "--local", "core.autocrlf", truthy_val]);
            repo.write_file("a.txt", &mod_bytes);

            let data_dir = ExclusiveTempDir::new_or_panic(&format!(
                "turret-m12-r6-p1-08-true-{truthy_val}-data"
            ));
            let mgr = repo.new_isolated_manager(data_dir.path());
            let (handle, snap0) = mgr
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open truthy repo");
            let diff = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: "a.txt".to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap0.state_version,
                    index_version: snap0.index_version,
                    request_id: Some(format!("req-r6-p1-08-t-{truthy_val}")),
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read diff");
            let err = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: "a.txt".to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Discard,
                    hunk_index: 0,
                    hunk_id: Some("hunk-0".to_string()),
                    source_fingerprint: diff.source_fingerprint,
                    ignore_whitespace: false,
                    operation_id: format!("op-r6-p1-08-t-{truthy_val}"),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect_err("truthy autocrlf on LF file must protect unselected LF lines from CRLF rewrite");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
            assert!(
                !err.message.contains("无法识别"),
                "truthy alias '{truthy_val}' must be parsed as true rather than unknown config, got: {}",
                err.message
            );
            assert_eq!(repo.read_file("a.txt"), mod_bytes);
        }
    });
}

/// P1-R5-09：17 MiB 纯 LF 已跟踪文件只改一行，在 `text eol=lf` 与 `core.autocrlf=input` 下均可流式验证并成功完成单块 Discard（不再受 16 MiB 硬上限误拒）。
#[test]
fn m12_r6_p1_09_large_17mib_file_with_eol_lf_and_autocrlf_input_allows_hunk_discard() {
    let rt = build_test_rt();
    rt.block_on(async {
        let mut base = Vec::with_capacity(17 * 1024 * 1024 + 128);
        base.extend_from_slice(b"first-line-original\n");
        let filler_line = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n";
        while base.len() < 17 * 1024 * 1024 {
            base.extend_from_slice(filler_line);
        }
        let mut modified = Vec::with_capacity(base.len() + 32);
        modified.extend_from_slice(b"first-line-edited-17mib\n");
        modified.extend_from_slice(&base[b"first-line-original\n".len()..]);
        assert!(base.len() > 16 * 1024 * 1024);

        for (label, use_gitattributes) in [("eol_lf", true), ("autocrlf_input", false)] {
            let repo = TempGitRepo::new(&format!("turret-m12-r6-p1-09-{label}"), true);
            if use_gitattributes {
                repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
                repo.write_file(".gitattributes", b"huge.txt text eol=lf\n");
                repo.write_file("huge.txt", &base);
                repo.git_ok(&["add", ".gitattributes", "huge.txt"]);
            } else {
                repo.git_ok(&["config", "--local", "core.autocrlf", "input"]);
                repo.write_file("huge.txt", &base);
                repo.git_ok(&["add", "huge.txt"]);
            }
            repo.git_ok(&["commit", "-m", "feat: add 17MiB LF file"]);
            repo.write_file("huge.txt", &modified);

            let data_dir =
                ExclusiveTempDir::new_or_panic(&format!("turret-m12-r6-p1-09-{label}-data"));
            let mgr = repo.new_isolated_manager(data_dir.path());
            let (handle, snap0) = mgr
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open 17MiB repo");

            let diff = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: "huge.txt".to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap0.state_version,
                    index_version: snap0.index_version,
                    request_id: Some(format!("req-r6-p1-09-{label}")),
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read diff for 17MiB file");
            assert_eq!(diff.hunk_count, 1);

            apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: "huge.txt".to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Discard,
                    hunk_index: 0,
                    hunk_id: Some("hunk-0".to_string()),
                    source_fingerprint: diff.source_fingerprint,
                    ignore_whitespace: false,
                    operation_id: format!("op-r6-p1-09-{label}"),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| {
                panic!("17MiB LF file ({label}) hunk discard must succeed without 16MiB cap, got: {e:?}")
            });
            assert_eq!(
                repo.read_file("huge.txt"),
                base,
                "17MiB file ({label}) must be restored exactly to index bytes"
            );
        }
    });
}

/// P1-R5-10：来源锚点被淘汰而解析缓存仍保留时，重新读取 Diff 命中缓存后必须同步重新绑定来源锚点，使紧随其后的 Hunk 写入成功。
#[test]
fn m12_r6_p1_10_re_read_diff_rebinds_source_anchor_after_eviction() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p1-10-anchor-evict", true);
        let (base_bytes, mod_bytes) = make_two_hunk_file_pair(b"\n", false);
        repo.write_file("a.txt", &base_bytes);
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add a.txt"]);
        repo.write_file("a.txt", &mod_bytes);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-10-data");
        let mgr = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = mgr
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 对照验证：先确认仅淘汰来源锚点后直接写（未重读）确实因缺失来源锚点被 StaleState 拒绝
        let diff_control = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: Some("req-r6-p1-10-ctrl".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("control read diff");
        reader::clear_diff_source_anchors_only_for_repo_for_test(&snap0.repo_id);

        let evicted_err = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_control.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r6-p1-10-before-reread".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("evicted source anchor must reject write before re-read");
        assert_eq!(evicted_err.code, AppErrorCode::StaleState);

        // 2. 在新快照版本下完整复现 P1-R5-10：
        //    首次读取进入 DIFF_SESSION_CACHE 与 DIFF_SOURCE_ANCHOR_CACHE -> 仅淘汰来源锚点（保留解析缓存）
        //    -> 同版本重新读取 Diff（真实命中 DIFF_SESSION_CACHE！）-> 同步重新绑定来源锚点 -> 立即写入成功！
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh after control reject");
        let diff0 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: Some("req-r6-p1-10-0".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("initial read diff at snap1");

        // 仅淘汰来源锚点缓存，保留 snap1 对应的解析缓存
        reader::clear_diff_source_anchors_only_for_repo_for_test(&snap1.repo_id);

        // 同版本重新读取 Diff（命中 DIFF_SESSION_CACHE）-> 必须同步重新绑定来源锚点
        let diff1 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: Some("req-r6-p1-10-1".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("re-read diff hitting session cache");
        assert_eq!(diff1.source_fingerprint, diff0.source_fingerprint);

        // 3. 立即在同版本执行 Hunk 写入 -> 必须成功，并逐字节核对真实 Index blob 与工作区字节（P2-R6-01）
        apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff1.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r6-p1-10-after-reread".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("hunk write immediately after cached diff re-read MUST succeed");
        let mut expected_staged_hunk0 = Vec::new();
        for i in 1..=20 {
            let line = if i == 2 {
                "line-02-edited-hunk0\n".to_string()
            } else {
                format!("line-{i:02}\n")
            };
            expected_staged_hunk0.extend_from_slice(line.as_bytes());
        }
        assert_eq!(
            read_index_blob_bytes(&repo, "a.txt"),
            expected_staged_hunk0,
            "Index blob after staging hunk 0 must contain exactly hunk 0 and not hunk 1"
        );
        assert_eq!(
            repo.read_file("a.txt"),
            mod_bytes,
            "Worktree bytes must remain completely unchanged after staging hunk 0"
        );
    });
}

/// P1-R5-11：批量 Discard 270 个根目录文件时共享已核验父目录句柄（仅持 1 个目录 FD），绝不在 256 FD 上限下耗尽。
#[test]
fn m12_r6_p1_11_batch_discard_270_files_shares_pinned_dir_handle_without_fd_exhaustion() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p1-11-fd-share", true);
        let mut paths = Vec::with_capacity(270);
        for i in 0..270 {
            let name = format!("f_{i:03}.txt");
            repo.write_file(&name, format!("payload-{i}\n").as_bytes());
            paths.push(name);
        }

        // 1. 直接核验 PinnedAncestorDirPool 绑定 270 个根目录文件仅打开 1 个目录句柄
        let canon_root = fs::canonicalize(repo.path()).expect("canonicalize repo");
        let case_sensitive = platform::is_dir_case_sensitive(&canon_root);
        let mut pool = PinnedAncestorDirPool::new(case_sensitive);
        let mut chains = Vec::with_capacity(270);
        for p in &paths {
            let chain = PinnedWorktreeAncestorChain::bind_with_pool(
                &canon_root,
                Path::new(p),
                p,
                false,
                &mut pool,
            )
            .expect("bind root file via shared pool");
            chains.push(chain);
        }
        assert_eq!(
            pool.handle_count(),
            1,
            "270 root files must share exactly 1 pinned directory handle instead of opening 270 FDs"
        );
        drop(chains);
        drop(pool);

        // 2. 端到端通过正式 IPC 一次性准备并 Discard 全部 270 个文件
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p1-11-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open 270-file repo");

        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: paths.clone(),
            },
        )
        .await
        .expect("prepare 270 files");
        assert_eq!(prepared.expected_targets.len(), 270);

        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared.repo_id,
                paths: paths.clone(),
                expected_targets: prepared.expected_targets,
                operation_id: "op-r6-p1-11-270".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect("batch discard of 270 files must succeed");
        assert!(!resp.partial_failure);
        assert_eq!(resp.results.len(), 270);
        for p in &paths {
            assert!(!repo.path().join(p).exists(), "file '{p}' should be discarded");
        }
    });
}

/// P2-R5-02：`ScopedScanWorktreeCapGuard::for_repo` 仅对绑定的测试仓库生效，绝不污染同进程其他并行测试仓库。
#[test]
fn m12_r6_p2_02_scan_worktree_cap_guard_isolated_per_repo() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo_a = TempGitRepo::new("turret-m12-r6-p2-02-a", true);
        let repo_b = TempGitRepo::new("turret-m12-r6-p2-02-b", true);
        for i in 0..5 {
            repo_a.write_file(&format!("a{i}.txt"), b"untracked-a\n");
            repo_b.write_file(&format!("b{i}.txt"), b"untracked-b\n");
        }

        // 仅将 repo_a 扫描工作区指纹上限降至 2
        let _cap_a = reader::ScopedScanWorktreeCapGuard::for_repo(repo_a.path(), 2);

        let data_a = ExclusiveTempDir::new_or_panic("turret-m12-r6-p2-02-data-a");
        let data_b = ExclusiveTempDir::new_or_panic("turret-m12-r6-p2-02-data-b");
        let mgr_a = repo_a.new_isolated_manager(data_a.path());
        let mgr_b = repo_b.new_isolated_manager(data_b.path());

        let (handle_a, _) = mgr_a
            .open_repo_handle(repo_a.path(), None)
            .await
            .expect("open repo_a");
        let (handle_b, _) = mgr_b
            .open_repo_handle(repo_b.path(), None)
            .await
            .expect("open repo_b");

        let (_, _, pub_a) = handle_a.latest_published_worktree_targets();
        let (_, _, pub_b) = handle_b.latest_published_worktree_targets();
        assert_eq!(pub_a.len(), 2, "repo_a must observe its own cap=2");
        assert_eq!(
            pub_b.len(),
            5,
            "repo_b must NOT be affected by repo_a's scoped cap guard"
        );
    });
}

/// P2-R5-03：按需准备确认基线表在装满 65,536 项后再批量插入 65,536 项全新目标时，
/// 通过 BTreeMap O(k log N) LRU 淘汰必须在短时间内完成，旧 65,536 项全部淘汰、新 65,536 项全部绑定新代次凭据。
#[test]
fn m12_r6_p2_03_prepared_table_bulk_lru_eviction_is_fast_and_preserves_tokens() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r6-p2-03-bulk-lru", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r6-p2-03-data");
        let mgr = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = mgr
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        handle.clear_published_worktree_targets_for_test();

        let session_gen = handle.session_token().session_generation();
        let batch_size = 65_536usize;

        let mut first_batch = HashMap::with_capacity(batch_size);
        for i in 0..batch_size {
            first_batch.insert(format!("old_{i:05}.txt"), reader::WorktreeTargetFingerprint::Missing);
        }
        let tok1 = handle
            .register_prepared_worktree_targets(
                session_gen,
                snap0.state_version,
                snap0.index_version,
                first_batch,
            )
            .expect("register first 65,536 targets");

        let mut second_batch = HashMap::with_capacity(batch_size);
        for i in 0..batch_size {
            second_batch.insert(format!("new_{i:05}.txt"), reader::WorktreeTargetFingerprint::Missing);
        }
        let started = Instant::now();
        let tok2 = handle
            .register_prepared_worktree_targets(
                session_gen,
                snap0.state_version,
                snap0.index_version,
                second_batch,
            )
            .expect("bulk replace 65,536 targets");
        let elapsed = started.elapsed();

        assert_ne!(tok1, tok2);
        assert!(
            elapsed < Duration::from_secs(5),
            "65,536-entry bulk LRU eviction must be O(k log N) fast, elapsed={elapsed:?}"
        );

        let (_, _, _, prepared_map) = handle.latest_discard_worktree_targets();
        assert_eq!(prepared_map.len(), batch_size);
        assert!(!prepared_map.contains_key("old_00000.txt"));
        assert!(!prepared_map.contains_key("old_65535.txt"));
        assert_eq!(
            prepared_map.get("new_00000.txt").map(|b| b.preparation_token.as_str()),
            Some(tok2.as_str())
        );
        assert_eq!(
            prepared_map.get("new_65535.txt").map(|b| b.preparation_token.as_str()),
            Some(tok2.as_str())
        );
    });
}
