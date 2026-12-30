//! Wave 2A 第 7 轮独立复审（R6）全部 5 P0 + 12 P1 + 3 P2 定向回归测试
//!
//! 严守 D0 测试隔离红线（独立临时根、受控隔离 Git 配置、隔离应用数据与隔离废纸篓、严禁触发外部 Hook），零新增平台 `#[cfg]`。

use super::*;
use crate::env_fix::CancellationToken;
use crate::git::cli_writer::discard_guard::PinnedAncestorDirPool;
use crate::git::cli_writer::gitignore::{append_gitignore_with_hooks, GitignoreTestHooks};
use crate::git::cli_writer::hunk_discard::{
    verify_discard_result_unselected_bytes_streaming, StreamingLineRegionDigest,
};
use crate::git::patcher::HunkDiscardUnselectedSpec;
use crate::ipc::{
    AppendGitignoreRequest, ApplyHunkRequest, DiffBasis, DiffRequest, DiscardFileOutcomeKind,
    DiscardFilesRequest, HunkAction, IgnoreRuleMode, PrepareDiscardFilesRequest,
};
use crate::platform::{self, ExclusiveTempDir, PlatformTarget, TrashTarget};
use crate::repo_manager::RepoHandle;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 辅助：在 POSIX（macOS / Linux）读取路径八进制权限位（零平台 `#[cfg]`，仅依赖系统 `/usr/bin/stat`）
fn read_posix_mode_octal(path: &Path) -> u32 {
    let out = match platform::current_platform() {
        PlatformTarget::MacOs => std::process::Command::new("/usr/bin/stat")
            .args(["-f", "%Lp"])
            .arg(path)
            .output()
            .expect("run macOS stat"),
        PlatformTarget::Linux => std::process::Command::new("/usr/bin/stat")
            .args(["-c", "%a"])
            .arg(path)
            .output()
            .expect("run Linux stat"),
        PlatformTarget::Windows => panic!("read_posix_mode_octal called on Windows"),
    };
    assert!(
        out.status.success(),
        "stat failed for '{}': {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    u32::from_str_radix(&raw, 8)
        .unwrap_or_else(|e| panic!("invalid octal mode '{raw}' for '{}': {e}", path.display()))
}

/// 辅助：读取 Unstaged Diff 并执行单个 Hunk 撤销
async fn read_unstaged_diff(
    handle: &Arc<RepoHandle>,
    snap: &crate::ipc::RepoSnapshot,
    repo_path: &str,
    env_state: &EnvFixState,
) -> crate::ipc::DiffResponse {
    reader::read_file_diff_with_env(
        handle,
        DiffRequest {
            repo_id: snap.repo_id.clone(),
            repo_path: repo_path.to_string(),
            basis: DiffBasis::Unstaged,
            ignore_whitespace: false,
            state_version: snap.state_version,
            index_version: snap.index_version,
            request_id: Some(format!("req-diff-{repo_path}")),
            hunk_index: None,
            chunk_index: None,
            commit_oid: None,
            parent_oid: None,
        },
        env_state,
    )
    .await
    .unwrap_or_else(|e| panic!("read unstaged diff for '{repo_path}' failed: {e}"))
}

/// P0-R6-01：空名称过滤驱动（`[filter ""]` + `.gitattributes` `filter=`）不得绕过转换检查，
/// 只撤销第一块时绝不得删除第二块附近的 `LOCAL:` 本地备注，且无过滤普通对照文件可正常逐字节精确撤销。
#[test]
fn m12_r7_p0_01_empty_name_filter_driver_cannot_delete_unselected_hunk_or_local_notes() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p0-01-empty-filter", true);
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        repo.git_ok(&["config", "--local", "filter..clean", "sed '/^LOCAL:/d'"]);
        repo.git_ok(&["config", "--local", "filter..smudge", "cat"]);
        repo.write_file(".gitattributes", b"a.txt filter=\n");

        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("line-{i:02}\n"));
        }
        repo.write_file("a.txt", base.as_bytes());
        repo.write_file("plain.txt", base.as_bytes());
        repo.git_ok(&["add", ".gitattributes", "a.txt", "plain.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed empty-name filter driver fixture"]);

        let mut worktree_a = String::new();
        let mut worktree_plain = String::new();
        let mut expected_plain_after = String::new();
        for i in 1..=20 {
            match i {
                2 => {
                    worktree_a.push_str("line-02-edited-hunk0\n");
                    worktree_plain.push_str("line-02-edited-hunk0\n");
                    expected_plain_after.push_str("line-02\n");
                }
                17 => {
                    worktree_a.push_str("LOCAL: keep-me-intact-unselected-note\n");
                    worktree_a.push_str("line-17\n");
                    worktree_plain.push_str("line-17\n");
                    expected_plain_after.push_str("line-17\n");
                }
                18 => {
                    worktree_a.push_str("line-18-edited-hunk1\n");
                    worktree_plain.push_str("line-18-edited-hunk1\n");
                    expected_plain_after.push_str("line-18-edited-hunk1\n");
                }
                _ => {
                    let s = format!("line-{i:02}\n");
                    worktree_a.push_str(&s);
                    worktree_plain.push_str(&s);
                    expected_plain_after.push_str(&s);
                }
            }
        }
        repo.write_file("a.txt", worktree_a.as_bytes());
        repo.write_file("plain.txt", worktree_plain.as_bytes());

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p0-01-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 绑定空名称过滤驱动的 a.txt：撤销 Hunk 0 必须拒绝且逐字节保留工作区（含第二块和 LOCAL: 备注）
        let diff_a = read_unstaged_diff(&handle, &snap0, "a.txt", &repo.env_state).await;
        assert_eq!(diff_a.hunk_count, 2, "a.txt should have 2 distinct hunks");

        let err = apply_hunk(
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
                operation_id: "op-r7-p0-01-empty-filter".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("empty-name filter driver [filter \"\"] MUST NOT bypass conversion guard");
        assert_eq!(err.code, AppErrorCode::InvalidInput, "err={err:?}");
        assert_eq!(
            repo.read_file("a.txt"),
            worktree_a.as_bytes(),
            "a.txt worktree bytes (including hunk 1 and LOCAL: note) MUST remain byte-identical"
        );
        assert_eq!(
            read_index_blob_bytes(&repo, "a.txt"),
            base.as_bytes(),
            "a.txt Index blob MUST remain untouched"
        );

        // 2. 同仓库无过滤普通文件 plain.txt 必须正常放行并逐字节精确仅撤销第一块
        let snap_after_reject = handle.latest_snapshot();
        let diff_plain =
            read_unstaged_diff(&handle, &snap_after_reject, "plain.txt", &repo.env_state).await;
        assert_eq!(diff_plain.hunk_count, 2);
        let _snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap_after_reject.repo_id.clone(),
                repo_path: "plain.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_plain.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p0-01-plain-control".to_string(),
                expected_state_version: snap_after_reject.state_version,
                expected_index_version: snap_after_reject.index_version,
            },
            None,
        )
        .await
        .expect("plain control file without filter= must succeed");
        assert_eq!(
            repo.read_file("plain.txt"),
            expected_plain_after.as_bytes(),
            "plain.txt must restore ONLY hunk 0 and preserve hunk 1 byte-for-byte"
        );
        assert_eq!(read_index_blob_bytes(&repo, "plain.txt"), base.as_bytes());
    });
}

/// P0-R6-02：`core.autocrlf=true` 时，撤销包含文件唯一孤立 `\r` 的第一块不得导致整文件 LF 被重写为 CRLF 改写未选第二块；
/// 无论 Git 是否尝试重写行尾，发布前流式未选字节保真校验必须杜绝任何未选区域被改写。
#[test]
fn m12_r7_p0_02_autocrlf_true_removing_sole_isolated_cr_cannot_rewrite_unselected_hunk_to_crlf() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p0-02-sole-cr", true);
        // 先在 core.autocrlf=false 下将纯 LF 基准文件写入 Index 与 HEAD
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        let mut base = Vec::new();
        for i in 1..=20 {
            base.extend_from_slice(format!("line-{i:02}\n").as_bytes());
        }
        repo.write_file("cr.txt", &base);
        repo.git_ok(&["add", "cr.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed pure LF index blob"]);

        // 开启 core.autocrlf=true，在第一块插入全文件唯一的孤立 `\r`，远处第二块保持纯 LF 修改
        repo.git_ok(&["config", "--local", "core.autocrlf", "true"]);
        let mut dirty = Vec::new();
        let mut expected_if_preserved = Vec::new();
        for i in 1..=20 {
            match i {
                2 => {
                    dirty.extend_from_slice(b"edit\rvalue\n");
                    expected_if_preserved.extend_from_slice(b"line-02\n");
                }
                18 => {
                    dirty.extend_from_slice(b"line-18-unselected-lf\n");
                    expected_if_preserved.extend_from_slice(b"line-18-unselected-lf\n");
                }
                _ => {
                    let line = format!("line-{i:02}\n");
                    dirty.extend_from_slice(line.as_bytes());
                    expected_if_preserved.extend_from_slice(line.as_bytes());
                }
            }
        }
        repo.write_file("cr.txt", &dirty);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p0-02-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff = read_unstaged_diff(&handle, &snap0, "cr.txt", &repo.env_state).await;
        assert_eq!(diff.hunk_count, 2, "cr.txt must expose 2 hunks");

        let res = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "cr.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p0-02-sole-cr".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await;

        let after_bytes = repo.read_file("cr.txt");
        match res {
            Err(err) => {
                assert_eq!(err.code, AppErrorCode::InvalidInput, "err={err:?}");
                assert_eq!(
                    after_bytes, dirty,
                    "on rejection original file bytes MUST be preserved verbatim"
                );
            }
            Ok(_) => {
                // 若当前平台/Git 版本成功应用且未改写未选区域，则必须逐字节完全等于预期纯 LF 结果（绝无 CRLF）
                assert_eq!(
                    after_bytes, expected_if_preserved,
                    "unselected bytes MUST remain pure LF without CRLF rewrite"
                );
                assert!(
                    !after_bytes.windows(2).any(|w| w == b"\r\n"),
                    "result MUST NOT contain any CRLF rewrite"
                );
            }
        }
        assert_eq!(read_index_blob_bytes(&repo, "cr.txt"), base);

        // 同时直接验证流式未选字节保真校验器：若隔离副本结果把未选后缀从 LF 改写为 CRLF，必被拦截！
        let spec = HunkDiscardUnselectedSpec {
            prefix_lines: 1,
            changed_new_lines: 1,
            changed_old_lines: 1,
            orig_inner_ctx_offsets: Vec::new(),
            result_inner_ctx_offsets: Vec::new(),
        };
        let mut orig_digest = StreamingLineRegionDigest::new(1, 2, Vec::new());
        orig_digest.feed(&dirty);
        let orig_summary = orig_digest.finish();

        let scratch = ExclusiveTempDir::new_or_panic("turret-m12-r7-p0-02-verify");
        let crlf_rewritten_path = scratch.path().join("rewritten.txt");
        let mut crlf_bytes = Vec::new();
        for line in expected_if_preserved.split(|&b| b == b'\n') {
            if !line.is_empty() {
                crlf_bytes.extend_from_slice(line);
                crlf_bytes.extend_from_slice(b"\r\n");
            }
        }
        fs::write(&crlf_rewritten_path, &crlf_bytes).expect("write crlf rewritten fixture");
        let verify_err = verify_discard_result_unselected_bytes_streaming(
            &crlf_rewritten_path,
            &orig_summary,
            &spec,
            None,
            "cr.txt",
        )
        .expect_err("LF->CRLF rewrite of unselected lines MUST be rejected by streaming verifier");
        assert_eq!(verify_err.code, AppErrorCode::InvalidInput);
        assert!(verify_err.message.contains("未选区域"));
    });
}

/// P0-R6-03：转换往返校验在启用 Split Index（`sharedIndexExpire=now`、`maxPercentChange=0`）的真实仓库上，
/// 绝不得触碰、新建或清理真实 `.git/index` 或任何 `.git/sharedindex.*` 文件。
#[test]
fn m12_r7_p0_03_conversion_roundtrip_never_touches_or_prunes_real_split_index() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p0-03-split-index", true);
        repo.write_file(".gitattributes", b"conv.txt text eol=lf\n");
        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("line-{i:02}\n"));
        }
        repo.write_file("conv.txt", base.as_bytes());
        repo.write_file("other.txt", b"other v1\n");
        repo.git_ok(&["add", ".gitattributes", "conv.txt", "other.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed split index repo"]);

        // 启用 Split Index 并配置立即过期策略，使真实仓库生成 sharedindex.*
        repo.git_ok(&["config", "--local", "core.splitIndex", "true"]);
        repo.git_ok(&["config", "--local", "splitIndex.sharedIndexExpire", "now"]);
        repo.git_ok(&["config", "--local", "splitIndex.maxPercentChange", "0"]);
        repo.git_ok(&["update-index", "--split-index"]);
        repo.write_file("other.txt", b"other staged v2\n");
        repo.git_ok(&["add", "other.txt"]);

        let mut dirty = String::new();
        let mut expected_after = String::new();
        for i in 1..=20 {
            match i {
                2 => {
                    dirty.push_str("line-02-hunk0\n");
                    expected_after.push_str("line-02\n");
                }
                18 => {
                    dirty.push_str("line-18-hunk1\n");
                    expected_after.push_str("line-18-hunk1\n");
                }
                _ => {
                    let s = format!("line-{i:02}\n");
                    dirty.push_str(&s);
                    expected_after.push_str(&s);
                }
            }
        }
        repo.write_file("conv.txt", dirty.as_bytes());

        let snapshot_shared_indexes = |git_dir: &Path| -> BTreeMap<OsString, Vec<u8>> {
            let mut map = BTreeMap::new();
            for entry in fs::read_dir(git_dir).expect("read .git dir") {
                let entry = entry.expect("dir entry");
                let name = entry.file_name();
                if name.to_string_lossy().starts_with("sharedindex.") {
                    map.insert(name, fs::read(entry.path()).expect("read sharedindex"));
                }
            }
            map
        };

        let git_dir = repo.path().join(".git");
        let index_before = fs::read(git_dir.join("index")).expect("read .git/index before");
        let shared_before = snapshot_shared_indexes(&git_dir);
        assert!(
            !shared_before.is_empty(),
            "test setup must generate at least one real .git/sharedindex.* file"
        );

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p0-03-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open split-index repo");

        let diff = read_unstaged_diff(&handle, &snap0, "conv.txt", &repo.env_state).await;
        assert_eq!(diff.hunk_count, 2);

        // 对需要真实往返校验的 conv.txt 执行 Hunk Discard
        let _snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "conv.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p0-03-split-index".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("hunk discard on text eol=lf file in split-index repo must succeed");

        assert_eq!(
            repo.read_file("conv.txt"),
            expected_after.as_bytes(),
            "conv.txt must restore ONLY hunk 0 byte-for-byte"
        );

        // 严格核对真实 .git/index 与全部 sharedindex.* 文件集合及逐字节完全不变
        let index_after = fs::read(git_dir.join("index")).expect("read .git/index after");
        let shared_after = snapshot_shared_indexes(&git_dir);
        assert_eq!(
            index_after, index_before,
            "real .git/index bytes MUST NOT be modified by conversion roundtrip check"
        );
        assert_eq!(
            shared_after.keys().collect::<Vec<_>>(),
            shared_before.keys().collect::<Vec<_>>(),
            "real .git/sharedindex.* file set MUST NOT be added or pruned"
        );
        assert_eq!(
            shared_after, shared_before,
            "real .git/sharedindex.* bytes MUST remain byte-identical"
        );

        // 确认真实索引完好可读
        let ls_out = repo.git_raw(&["--no-optional-locks", "ls-files", "--stage"]);
        assert!(
            ls_out.status.success(),
            "real split index must remain readable after hunk discard: {}",
            String::from_utf8_lossy(&ls_out.stderr)
        );
    });
}

/// P0-R6-04：转换往返校验（无论成功还是失败路径）必须严守 D0 Hook 隔离，绝不执行外部 `core.hooksPath/post-index-change`。
#[test]
fn m12_r7_p0_04_conversion_roundtrip_never_executes_external_post_index_change_hook() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX shell post-index-change 哨兵仅在 POSIX 执行，跳过");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p0-04-hooks", true);
        let external_hooks_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p0-04-ext-hooks");
        let hook_marker = external_hooks_dir.path().join("post-index-change.ran");
        let hook_script = external_hooks_dir.path().join("post-index-change");
        fs::write(
            &hook_script,
            format!(
                "#!/bin/sh\nprintf 'fired\\n' >> '{}'\nexit 0\n",
                hook_marker.display()
            ),
        )
        .expect("write external post-index-change hook");
        platform::set_executable_permissions(&hook_script).expect("chmod hook");

        repo.write_file(".gitattributes", b"ok.txt text eol=lf\nbad.txt text eol=crlf\n");
        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("line-{i:02}\n"));
        }
        repo.write_file("ok.txt", base.as_bytes());
        repo.write_file("bad.txt", base.as_bytes());
        repo.git_ok(&["add", ".gitattributes", "ok.txt", "bad.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed hooks fixture"]);

        // 配置外部 core.hooksPath
        repo.git_ok(&[
            "config",
            "--local",
            "core.hooksPath",
            external_hooks_dir.path().to_str().expect("utf8 hooks path"),
        ]);

        let mut dirty_ok = String::new();
        let mut expected_ok = String::new();
        for i in 1..=20 {
            match i {
                2 => {
                    dirty_ok.push_str("line-02-h0\n");
                    expected_ok.push_str("line-02\n");
                }
                18 => {
                    dirty_ok.push_str("line-18-h1\n");
                    expected_ok.push_str("line-18-h1\n");
                }
                _ => {
                    let s = format!("line-{i:02}\n");
                    dirty_ok.push_str(&s);
                    expected_ok.push_str(&s);
                }
            }
        }
        repo.write_file("ok.txt", dirty_ok.as_bytes());
        repo.write_file("bad.txt", dirty_ok.as_bytes());

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p0-04-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 成功路径：ok.txt (text eol=lf) 经真实 update-index 往返校验并成功撤销 -> 外部 Hook 绝不得运行
        let diff_ok = read_unstaged_diff(&handle, &snap0, "ok.txt", &repo.env_state).await;
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "ok.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ok.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p0-04-ok".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("ok.txt hunk discard must succeed");
        assert_eq!(repo.read_file("ok.txt"), expected_ok.as_bytes());
        assert!(
            !hook_marker.exists(),
            "external post-index-change hook MUST NOT execute on conversion roundtrip success path"
        );

        // 2. 失败路径：bad.txt (text eol=crlf 但工作区为 LF) 往返校验必拒 -> 外部 Hook 同样绝不得运行
        let diff_bad = read_unstaged_diff(&handle, &snap1, "bad.txt", &repo.env_state).await;
        let err_bad = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "bad.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_bad.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p0-04-bad".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("bad.txt LF under eol=crlf must be rejected by roundtrip verifier");
        assert_eq!(err_bad.code, AppErrorCode::InvalidInput);
        assert_eq!(repo.read_file("bad.txt"), dirty_ok.as_bytes());
        assert!(
            !hook_marker.exists(),
            "external post-index-change hook MUST NOT execute on conversion roundtrip failure path"
        );

        // 3. P0-R7-05 合规对照：绝不主动执行仓外 `core.hooksPath` 钩子！
        //    改为静态验证外部钩子脚本文件、权限、内容与本地配置均有效，并在独立新建的纯仓内 `.git/hooks/post-index-change`
        //    样仓（无仓外 core.hooksPath）验证当前 Git 二进制确实支持触发 post-index-change（零外部 Hook 执行同时杜绝假绿）。
        assert!(hook_script.is_file(), "external hook script file must exist");
        assert!(
            platform::is_git_executable_mode(&fs::symlink_metadata(&hook_script).expect("stat ext hook")),
            "external hook script must have executable bit set"
        );
        let hook_body = fs::read_to_string(&hook_script).expect("read external hook script");
        assert!(
            hook_body.contains("post-index-change.ran"),
            "external hook script content must reference marker"
        );
        assert_eq!(
            repo.git_stdout(&["config", "--local", "--get", "core.hooksPath"]).trim(),
            external_hooks_dir.path().to_str().expect("utf8 hooks path"),
            "repo local core.hooksPath must point to external hooks dir"
        );
        assert!(
            !hook_marker.exists(),
            "D0 redline: external core.hooksPath hook MUST NEVER be executed at any point in the test"
        );

        let inner_ctrl_repo = TempGitRepo::new("turret-m12-r7-p0-04-inner-hook-ctrl", true);
        let inner_marker = inner_ctrl_repo.path().join(".git").join("inner-post-index-change.ran");
        let inner_hook = inner_ctrl_repo.path().join(".git").join("hooks").join("post-index-change");
        fs::create_dir_all(inner_hook.parent().expect("hooks parent")).expect("mkdir .git/hooks");
        fs::write(
            &inner_hook,
            format!(
                "#!/bin/sh\nprintf 'inner-fired\\n' >> '{}'\nexit 0\n",
                inner_marker.display()
            ),
        )
        .expect("write controlled internal .git/hooks/post-index-change");
        platform::set_executable_permissions(&inner_hook).expect("chmod inner hook");
        inner_ctrl_repo.write_file("probe_inner.txt", b"trigger-inner\n");
        let inner_add = inner_ctrl_repo.git_raw(&["add", "probe_inner.txt"]);
        assert!(inner_add.status.success());
        assert!(
            inner_marker.exists(),
            "control check: controlled in-repo .git/hooks/post-index-change must confirm Git supports post-index-change"
        );
    });
}

/// P0-R6-05：整文件 Discard 预览基线与复核覆盖 macOS xattr 与资源分支：
/// - 预览后、确认前新增独立 xattr / `com.apple.ResourceFork`（保留正文、inode、mode、mtime）必须触发 `StaleState` 拒绝且保留原文件与新增附属数据；
/// - 预览前已存在的 xattr / `com.apple.ResourceFork` 在正式确认恢复后必须与正文一起完整保留，绝不因 `git restore --worktree` 静默丢失；
/// - 普通无 xattr 文件仍正常恢复。
#[test]
fn m12_r7_p0_05_file_discard_detects_post_preview_xattr_and_preserves_preexisting_xattr() {
    if platform::current_platform() != PlatformTarget::MacOs {
        eprintln!("[M12-ENV-UNSUPPORTED] macOS xattr / com.apple.ResourceFork 回归仅在 macOS 执行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p0-05-xattr", true);
        repo.write_file("asset.txt", b"committed-body-v1\n");
        repo.write_file("plain.txt", b"plain-base\n");
        repo.git_ok(&["add", "asset.txt", "plain.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed xattr file discard fixture"]);

        repo.write_file("asset.txt", b"worktree-dirty-body\n");
        repo.write_file("plain.txt", b"plain-dirty\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p0-05-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p0-05-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 先完成预览（此时 asset.txt 尚无自定义 xattr / ResourceFork）
        let prep_before = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["asset.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare before xattr must succeed");

        // 2. 预览后、确认前：仅新增独立 xattr 与 com.apple.ResourceFork，并显式保留原正文、inode、权限与修改时间（mtime）
        let asset_path = repo.path().join("asset.txt");
        let mtime_ref_file = data_dir.path().join("mtime-ref.tmp");
        fs::write(&mtime_ref_file, b"").expect("create mtime ref");
        let st_copy_ref = std::process::Command::new("/usr/bin/touch")
            .arg("-r")
            .arg(&asset_path)
            .arg(&mtime_ref_file)
            .status()
            .expect("capture mtime into ref");
        assert!(st_copy_ref.success(), "touch -r capture failed");
        let mtime_before = fs::metadata(&asset_path)
            .expect("meta before")
            .modified()
            .expect("mtime before");
        let st1 = std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.turret.test.note", "post-preview-secret"])
            .arg(&asset_path)
            .status()
            .expect("xattr -w note");
        assert!(st1.success(), "xattr -w note failed");
        let st2 = std::process::Command::new("/usr/bin/xattr")
            .args(["-wx", "com.apple.ResourceFork", "deadbeefcafebabe"])
            .arg(&asset_path)
            .status()
            .expect("xattr -wx ResourceFork");
        assert!(st2.success(), "xattr -wx ResourceFork failed");
        // 还原 mtime 与预览前完全一致，严格复现评审报告中“保留正文、身份、执行位和修改时间”的场景
        let st_restore_mtime = std::process::Command::new("/usr/bin/touch")
            .arg("-r")
            .arg(&mtime_ref_file)
            .arg(&asset_path)
            .status()
            .expect("restore mtime after xattr");
        assert!(st_restore_mtime.success(), "touch -r restore failed");
        assert_eq!(
            fs::metadata(&asset_path)
                .expect("meta after xattr")
                .modified()
                .expect("mtime after"),
            mtime_before,
            "mtime must match pre-preview value so rejection proves xattr/ResourceFork coverage"
        );

        // 3. 在相同版本下提交原确认请求 -> 必须因 xattr/资源分支漂移拒绝 StaleState，正文与新增附属数据完好无损！
        let err_stale = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["asset.txt".to_string()],
                expected_targets: prep_before.expected_targets,
                operation_id: "op-r7-p0-05-post-preview-xattr".to_string(),
                expected_state_version: prep_before.state_version,
                expected_index_version: prep_before.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("post-preview new xattr/ResourceFork MUST be rejected as StaleState");
        assert_eq!(err_stale.code, AppErrorCode::StaleState, "err={err_stale:?}");
        assert_eq!(repo.read_file("asset.txt"), b"worktree-dirty-body\n");
        let xattrs_preserved =
            platform::read_file_xattrs(&fs::File::open(&asset_path).expect("open asset"))
                .expect("read xattrs after reject");
        assert!(
            xattrs_preserved
                .iter()
                .any(|(k, v)| k == b"com.turret.test.note" && v == b"post-preview-secret"),
            "post-preview xattr must remain intact after rejection"
        );
        assert!(
            xattrs_preserved.iter().any(|(k, v)| {
                k == b"com.apple.ResourceFork"
                    && v == &[0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe]
            }),
            "post-preview ResourceFork must remain intact after rejection"
        );

        // 4. 刷新并重新预览含 xattr/ResourceFork 的文件，再正式确认恢复 -> 必须恢复正文同时完整保留原有 xattr 与 ResourceFork！
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let prep_with_xattr = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["asset.txt".to_string(), "plain.txt".to_string()],
            },
            None,
        )
        .await
        .expect("re-prepare with xattr and plain file must succeed");

        let resp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["asset.txt".to_string(), "plain.txt".to_string()],
                expected_targets: prep_with_xattr.expected_targets,
                operation_id: "op-r7-p0-05-preserve-xattr".to_string(),
                expected_state_version: prep_with_xattr.state_version,
                expected_index_version: prep_with_xattr.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("discard of file with preexisting xattr and plain file must succeed");
        assert!(!resp.partial_failure);
        assert_eq!(resp.results.len(), 2);
        assert_eq!(resp.results[0].kind, DiscardFileOutcomeKind::RestoredTracked);
        assert_eq!(resp.results[1].kind, DiscardFileOutcomeKind::RestoredTracked);
        assert_eq!(repo.read_file("asset.txt"), b"committed-body-v1\n");
        assert_eq!(repo.read_file("plain.txt"), b"plain-base\n");

        let xattrs_after =
            platform::read_file_xattrs(&fs::File::open(&asset_path).expect("open asset after"))
                .expect("read xattrs after restore");
        assert!(
            xattrs_after
                .iter()
                .any(|(k, v)| k == b"com.turret.test.note" && v == b"post-preview-secret"),
            "preexisting xattr MUST be preserved after tracked file discard"
        );
        assert!(
            xattrs_after.iter().any(|(k, v)| {
                k == b"com.apple.ResourceFork"
                    && v == &[0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe]
            }),
            "preexisting ResourceFork MUST be preserved after tracked file discard"
        );
    });
}

/// P1-R6-01：普通已扫描目标（不清空已发布表）与混合批次均强制签发并校验 `preparationToken`，
/// 连续两次预览后重放第一次确认或绕过预览直接提交必须拒绝，且前端仅凭 `prepare_discard_files` 正式返回值即可完成提交。
#[test]
fn m12_r7_p1_01_scanned_targets_and_mixed_batch_enforce_preparation_token_against_replay() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p1-01-prep-token", true);
        repo.write_file("scanned.txt", b"base-v1\n");
        repo.git_ok(&["add", "scanned.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed scanned target"]);
        repo.write_file("scanned.txt", b"dirty-v2\n");
        repo.write_file("untracked.txt", b"ut-bytes\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-01-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-01-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 绝不清空已发布表！直接对普通已扫描目标连续预览两次
        let prep1 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["scanned.txt".to_string()],
            },
            None,
        )
        .await
        .expect("first prepare on scanned target");
        let tok1 = prep1.expected_targets[0].preparation_token.clone();
        assert!(
            !tok1.is_empty(),
            "scanned target MUST receive preparationToken on first prepare"
        );

        let prep2 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["scanned.txt".to_string()],
            },
            None,
        )
        .await
        .expect("second prepare on scanned target");
        let tok2 = prep2.expected_targets[0].preparation_token.clone();
        assert!(
            !tok2.is_empty(),
            "scanned target MUST receive preparationToken on second prepare"
        );
        assert_ne!(tok1, tok2, "subsequent preview MUST rotate preparationToken");

        // 1. 重放第一次预览确认必须拒绝 StaleState（且错误信息精准指向准备凭据而非版本过期）
        let err_replay_single = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["scanned.txt".to_string()],
                expected_targets: prep1.expected_targets,
                operation_id: "op-r7-p1-01-replay-single".to_string(),
                expected_state_version: prep1.state_version,
                expected_index_version: prep1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("replaying stale preview token on scanned target MUST be rejected");
        assert_eq!(err_replay_single.code, AppErrorCode::StaleState);
        assert!(
            err_replay_single.message.contains("准备凭据")
                || err_replay_single.message.contains("新预览"),
            "stale token replay must fail specifically on preparationToken check, got: {}",
            err_replay_single.message
        );
        assert_eq!(repo.read_file("scanned.txt"), b"dirty-v2\n");

        // 2. P2-R7-01：前一次失败触发写后重扫推进版本后，必须重新获取当前有效版本并建立新鲜准备基线，
        //    分别验证：(2a) 空 preparationToken 被入口校验以 InvalidInput 拒绝（P1-R7-01）；
        //    (2b) 携带未注册伪造合法格式 preparationToken 在当前有效版本下精准命中写层 StaleState 准备凭据拒绝（绝非版本过期）！
        let snap_for_missing = handle.refresh_snapshot(None).await.expect("refresh snapshot");
        let prep_valid_for_missing = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap_for_missing.repo_id.clone(),
                paths: vec!["scanned.txt".to_string()],
            },
            None,
        )
        .await
        .expect("fresh prepare for missing-token negative test");
        let forged_unregistered = probe_expected_targets(handle.worktree_root(), &["scanned.txt"]);
        let mut empty_tok_targets = forged_unregistered.clone();
        empty_tok_targets[0].preparation_token = String::new();
        let empty_tok_req = DiscardFilesRequest {
            repo_id: snap_for_missing.repo_id.clone(),
            paths: vec!["scanned.txt".to_string()],
            expected_targets: empty_tok_targets,
            operation_id: "op-r7-p1-01-empty-token".to_string(),
            expected_state_version: prep_valid_for_missing.state_version,
            expected_index_version: prep_valid_for_missing.index_version,
        };
        // 2a. IPC 校验层直接拒绝缺失/空 preparationToken（P1-R7-01）
        let ipc_val_err = crate::ipc::validate_discard_files_request(&empty_tok_req)
            .expect_err("IPC validator MUST reject empty preparationToken");
        assert_eq!(ipc_val_err.code, AppErrorCode::InvalidInput);
        let write_empty_err = discard_files_with_trash_target(
            &handle,
            empty_tok_req,
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("discard entry MUST reject empty preparationToken");
        assert_eq!(write_empty_err.code, AppErrorCode::InvalidInput);

        // 2b. 伪造格式合法但未经本次预览登记的 preparationToken 在当前有效版本下精准命中写层 StaleState 准备凭据拒绝（绝非版本过期）
        let err_forged_tok = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap_for_missing.repo_id.clone(),
                paths: vec!["scanned.txt".to_string()],
                expected_targets: forged_unregistered,
                operation_id: "op-r7-p1-01-forged-token".to_string(),
                expected_state_version: prep_valid_for_missing.state_version,
                expected_index_version: prep_valid_for_missing.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("unregistered forged preparationToken MUST be rejected");
        assert_eq!(err_forged_tok.code, AppErrorCode::StaleState);
        assert!(
            err_forged_tok.message.contains("准备凭据")
                || err_forged_tok.message.contains("新预览"),
            "forged token test on fresh version MUST fail on token check (not version drift), got: {}",
            err_forged_tok.message
        );

        // 3. 混合批次（已扫描 tracked + 未跟踪，其中将 untracked 移出发布表模拟混合扫描/未扫描批次）连续预览两次
        let snap_after_single = handle.latest_snapshot();
        handle.remove_published_worktree_target_for_test("untracked.txt");
        let mix_prep1 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap_after_single.repo_id.clone(),
                paths: vec!["scanned.txt".to_string(), "untracked.txt".to_string()],
            },
            None,
        )
        .await
        .expect("mixed batch first prepare");
        assert!(mix_prep1
            .expected_targets
            .iter()
            .all(|t| !t.preparation_token.is_empty()));

        let mix_prep2 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap_after_single.repo_id.clone(),
                paths: vec!["scanned.txt".to_string(), "untracked.txt".to_string()],
            },
            None,
        )
        .await
        .expect("mixed batch second prepare");
        assert_ne!(
            mix_prep1.expected_targets[0].preparation_token,
            mix_prep2.expected_targets[0].preparation_token,
            "mixed batch scanned target MUST rotate preparationToken"
        );

        let err_replay_mix = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap_after_single.repo_id.clone(),
                paths: vec!["scanned.txt".to_string(), "untracked.txt".to_string()],
                expected_targets: mix_prep1.expected_targets,
                operation_id: "op-r7-p1-01-replay-mix".to_string(),
                expected_state_version: mix_prep1.state_version,
                expected_index_version: mix_prep1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("replaying stale mixed batch preview MUST be rejected");
        assert_eq!(err_replay_mix.code, AppErrorCode::StaleState);
        assert!(
            err_replay_mix.message.contains("准备凭据")
                || err_replay_mix.message.contains("已被新预览替代"),
            "rejection must come from preparationToken mismatch, got: {}",
            err_replay_mix.message
        );
        assert_eq!(repo.read_file("scanned.txt"), b"dirty-v2\n");
        assert_eq!(repo.read_file("untracked.txt"), b"ut-bytes\n");

        // 4. 在拒绝重扫后，仅凭最新正式 prepare_discard_files 返回值直接构造请求提交 -> 必须成功！
        let snap_for_final = handle.latest_snapshot();
        let mix_prep_final = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap_for_final.repo_id.clone(),
                paths: vec!["scanned.txt".to_string(), "untracked.txt".to_string()],
            },
            None,
        )
        .await
        .expect("final formal prepare must succeed");
        let resp_ok = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap_for_final.repo_id.clone(),
                paths: mix_prep_final
                    .expected_targets
                    .iter()
                    .map(|t| t.repo_path.clone())
                    .collect(),
                expected_targets: mix_prep_final.expected_targets,
                operation_id: "op-r7-p1-01-valid-mix".to_string(),
                expected_state_version: mix_prep_final.state_version,
                expected_index_version: mix_prep_final.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("latest formal prepare response MUST execute cleanly");
        assert!(!resp_ok.partial_failure);
        assert_eq!(resp_ok.results.len(), 2);
        assert_eq!(repo.read_file("scanned.txt"), b"base-v1\n");
        assert!(!repo.path().join("untracked.txt").exists());
    });
}

/// P1-R6-02：其他路径配置 `filter.unspecified.*` 或 `filter.unset.*` 时，不得误拒未配置 filter 的普通文件与 `-filter` 文件；
/// 而显式绑定 `filter=unspecified` / `filter=unset` 的文件仍必须被正确拒绝。
#[test]
fn m12_r7_p1_02_plain_and_unset_filter_files_not_misrejected_by_named_filter_drivers() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p1-02-filter-names", true);
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        repo.git_ok(&[
            "config",
            "--local",
            "filter.unspecified.clean",
            "sed 's/alpha/SPECIFIED/g'",
        ]);
        repo.git_ok(&["config", "--local", "filter.unspecified.smudge", "cat"]);
        repo.git_ok(&[
            "config",
            "--local",
            "filter.unset.clean",
            "sed 's/alpha/UNSET_MOD/g'",
        ]);
        repo.git_ok(&["config", "--local", "filter.unset.smudge", "cat"]);

        repo.write_file(
            ".gitattributes",
            b"unset_attr.txt -filter\nlit_unspec.txt filter=unspecified\nlit_unset.txt filter=unset\n",
        );

        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("alpha-line-{i:02}\n"));
        }
        for name in ["plain.txt", "unset_attr.txt", "lit_unspec.txt", "lit_unset.txt"] {
            repo.write_file(name, base.as_bytes());
        }
        repo.git_ok(&[
            "add",
            ".gitattributes",
            "plain.txt",
            "unset_attr.txt",
            "lit_unspec.txt",
            "lit_unset.txt",
        ]);
        repo.git_ok(&["commit", "-m", "feat: seed named filter collision fixture"]);

        let mut dirty = String::new();
        let mut expected_after = String::new();
        for i in 1..=20 {
            match i {
                2 => {
                    dirty.push_str("alpha-line-02-h0\n");
                    expected_after.push_str("alpha-line-02\n");
                }
                18 => {
                    dirty.push_str("alpha-line-18-h1\n");
                    expected_after.push_str("alpha-line-18-h1\n");
                }
                _ => {
                    let s = format!("alpha-line-{i:02}\n");
                    dirty.push_str(&s);
                    expected_after.push_str(&s);
                }
            }
        }
        for name in ["plain.txt", "unset_attr.txt", "lit_unspec.txt", "lit_unset.txt"] {
            repo.write_file(name, dirty.as_bytes());
        }
        repo.write_file("ut_plain.txt", b"alpha untracked line\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-02-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, mut snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. plain.txt（未配置任何 filter 属性）必须放行且逐字节精确
        let diff_plain = read_unstaged_diff(&handle, &snap, "plain.txt", &repo.env_state).await;
        snap = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "plain.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_plain.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p1-02-plain".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
            None,
        )
        .await
        .expect("plain file MUST NOT be misrejected by unrelated filter.unspecified.*");
        assert_eq!(repo.read_file("plain.txt"), expected_after.as_bytes());

        // 2. unset_attr.txt（-filter）必须放行且逐字节精确
        let diff_unset_attr =
            read_unstaged_diff(&handle, &snap, "unset_attr.txt", &repo.env_state).await;
        let _ = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "unset_attr.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_unset_attr.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p1-02-neg-filter".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
            None,
        )
        .await
        .expect("-filter file MUST NOT be misrejected by unrelated filter.unset.*");
        assert_eq!(repo.read_file("unset_attr.txt"), expected_after.as_bytes());

        // 3. 显式 filter=unspecified 与 filter=unset 仍必须拒绝且不改原文件
        for (idx, real_filtered) in ["lit_unspec.txt", "lit_unset.txt"].iter().enumerate() {
            snap = handle.latest_snapshot();
            let d = read_unstaged_diff(&handle, &snap, real_filtered, &repo.env_state).await;
            let err = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap.repo_id.clone(),
                    repo_path: (*real_filtered).to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Discard,
                    hunk_index: 0,
                    hunk_id: Some("hunk-0".to_string()),
                    source_fingerprint: d.source_fingerprint,
                    ignore_whitespace: false,
                    operation_id: format!("op-r7-p1-02-real-{idx}"),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
                None,
            )
            .await
            .expect_err("explicit filter=unspecified / filter=unset driver MUST still be rejected");
            assert_eq!(err.code, AppErrorCode::InvalidInput, "file={real_filtered}, err={err:?}");
            assert_eq!(repo.read_file(real_filtered), dirty.as_bytes());
        }

        // 4. 未跟踪普通文件在存在 filter.unspecified.* 时执行 Hunk Stage 也不得被误拒
        snap = handle.latest_snapshot();
        let diff_ut = read_unstaged_diff(&handle, &snap, "ut_plain.txt", &repo.env_state).await;
        let _snap_ut = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "ut_plain.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ut.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p1-02-ut-stage".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
            None,
        )
        .await
        .expect("untracked plain file stage MUST NOT be misrejected by filter.unspecified.*");
        assert_eq!(
            read_index_blob_bytes(&repo, "ut_plain.txt"),
            b"alpha untracked line\n"
        );
    });
}

/// P1-R6-03：已删除文本文件（Unstaged Diff 新侧为 `/dev/null`、工作区当前 `Missing`）的 Hunk Discard
/// 必须能成功反向重建文件（含已删除父目录），并在工作区并发新建同名文件时禁止覆盖、保留新内容。
#[test]
fn m12_r7_p1_03_deleted_tracked_text_file_hunk_discard_recreates_without_overwrite() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p1-03-del-hunk", true);
        let root_body = b"root line 1\nroot line 2\nroot line 3\n";
        let nested_body = b"nested line A\nnested line B\n";
        let race_body = b"race base line 1\nrace base line 2\n";
        repo.write_file("deleted_root.txt", root_body);
        repo.write_file("deep/sub/deleted_nested.txt", nested_body);
        repo.write_file("deleted_race.txt", race_body);
        repo.git_ok(&[
            "add",
            "deleted_root.txt",
            "deep/sub/deleted_nested.txt",
            "deleted_race.txt",
        ]);
        repo.git_ok(&["commit", "-m", "feat: seed deleted text files"]);

        fs::remove_file(repo.path().join("deleted_root.txt")).expect("delete root file");
        fs::remove_dir_all(repo.path().join("deep")).expect("delete nested dir");
        fs::remove_file(repo.path().join("deleted_race.txt")).expect("delete race file");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-03-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, mut snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 根目录已删除文本文件 Hunk Discard 反向重建
        let diff_root = read_unstaged_diff(&handle, &snap, "deleted_root.txt", &repo.env_state).await;
        assert_eq!(diff_root.hunk_count, 1);
        snap = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "deleted_root.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_root.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p1-03-root".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
            None,
        )
        .await
        .expect("deleted root text file hunk discard MUST recreate file");
        assert_eq!(repo.read_file("deleted_root.txt"), root_body);
        assert_eq!(read_index_blob_bytes(&repo, "deleted_root.txt"), root_body);

        // 2. 连同已删除父目录的深层文本文件 Hunk Discard 反向重建
        let diff_nested =
            read_unstaged_diff(&handle, &snap, "deep/sub/deleted_nested.txt", &repo.env_state).await;
        assert_eq!(diff_nested.hunk_count, 1);
        snap = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "deep/sub/deleted_nested.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_nested.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p1-03-nested".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
            None,
        )
        .await
        .expect("deleted nested text file hunk discard MUST recreate parent dirs and file");
        assert_eq!(repo.read_file("deep/sub/deleted_nested.txt"), nested_body);

        // 3. 禁止覆盖：读完 deleted_race.txt Diff 后，工作区被外部新建同名文件 -> 必须拒绝且保留新建内容！
        let diff_race = read_unstaged_diff(&handle, &snap, "deleted_race.txt", &repo.env_state).await;
        repo.write_file("deleted_race.txt", b"CONCURRENT-NEW-FILE-DATA\n");
        let err_race = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "deleted_race.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_race.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p1-03-race".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
            None,
        )
        .await
        .expect_err("recreating deleted file when target concurrently appeared MUST reject");
        assert_eq!(err_race.code, AppErrorCode::StaleState, "err={err_race:?}");
        assert_eq!(
            repo.read_file("deleted_race.txt"),
            b"CONCURRENT-NEW-FILE-DATA\n",
            "concurrently created file MUST NOT be overwritten"
        );
    });
}

/// P1-R6-06：macOS 替换目标文件（Hunk Discard）与 `.gitignore`（Append Gitignore）时，
/// 必须保留文件级扩展 ACL（含显式 `deny` 条目）并逐字节读回核验。
#[test]
fn m12_r7_p1_06_macos_file_acl_preserved_on_hunk_discard_and_gitignore_append() {
    if platform::current_platform() != PlatformTarget::MacOs {
        eprintln!("[M12-ENV-UNSUPPORTED] macOS 扩展 ACL 保留回归仅在 macOS 执行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p1-06-acl", true);
        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("acl-line-{i:02}\n"));
        }
        repo.write_file("acl_target.txt", base.as_bytes());
        repo.write_file(".gitignore", b"*.bak\n");
        repo.git_ok(&["add", "acl_target.txt", ".gitignore"]);
        repo.git_ok(&["commit", "-m", "feat: seed acl fixture"]);

        let mut dirty = String::new();
        let mut expected_after = String::new();
        for i in 1..=20 {
            match i {
                2 => {
                    dirty.push_str("acl-line-02-edited\n");
                    expected_after.push_str("acl-line-02\n");
                }
                18 => {
                    dirty.push_str("acl-line-18-keep\n");
                    expected_after.push_str("acl-line-18-keep\n");
                }
                _ => {
                    let s = format!("acl-line-{i:02}\n");
                    dirty.push_str(&s);
                    expected_after.push_str(&s);
                }
            }
        }
        repo.write_file("acl_target.txt", dirty.as_bytes());
        repo.write_file("scratch.log", b"ignore me\n");

        // 结束时清理 ACL 防止影响临时目录清理
        struct ClearAclGuard(Vec<PathBuf>);
        impl Drop for ClearAclGuard {
            fn drop(&mut self) {
                for p in &self.0 {
                    let _ = std::process::Command::new("/bin/chmod")
                        .arg("-N")
                        .arg(p)
                        .status();
                }
            }
        }

        let target_path = repo.path().join("acl_target.txt");
        let gi_path = repo.path().join(".gitignore");
        let _acl_guard = ClearAclGuard(vec![target_path.clone(), gi_path.clone()]);

        // 为两个文件加上真实 macOS 显式拒绝读取扩展 ACL（保留当前用户可读写，显式拒绝 nobody 读取）
        for p in [&target_path, &gi_path] {
            let st = std::process::Command::new("/bin/chmod")
                .args(["+a", "user:nobody deny read"])
                .arg(p)
                .status()
                .expect("run chmod +a");
            assert!(st.success(), "chmod +a failed for {}", p.display());
        }

        let target_acl_before =
            platform::read_file_acl(&fs::File::open(&target_path).expect("open target"))
                .expect("read target acl before")
                .expect("target must have non-empty macOS ACL before hunk discard");
        let gi_acl_before =
            platform::read_file_acl(&fs::File::open(&gi_path).expect("open gitignore"))
                .expect("read gitignore acl before")
                .expect(".gitignore must have non-empty macOS ACL before append");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-06-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. Hunk Discard 替换 acl_target.txt 后必须逐字节保留文件级 ACL
        let diff = read_unstaged_diff(&handle, &snap0, "acl_target.txt", &repo.env_state).await;
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "acl_target.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p1-06-hunk-acl".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("hunk discard on file with macOS ACL must succeed");
        assert_eq!(repo.read_file("acl_target.txt"), expected_after.as_bytes());
        let target_acl_after =
            platform::read_file_acl(&fs::File::open(&target_path).expect("open target after"))
                .expect("read target acl after")
                .expect("target ACL MUST be preserved after hunk discard");
        assert_eq!(
            target_acl_after, target_acl_before,
            "macOS file ACL bytes MUST be preserved verbatim across hunk discard"
        );

        // 2. Append .gitignore 替换 .gitignore 后必须逐字节保留文件级 ACL
        let _gi_resp = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "scratch.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/scratch.log".to_string(),
                operation_id: "op-r7-p1-06-gi-acl".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("append_gitignore on .gitignore with macOS ACL must succeed");
        assert_eq!(repo.read_file(".gitignore"), b"*.bak\n/scratch.log\n");
        let gi_acl_after =
            platform::read_file_acl(&fs::File::open(&gi_path).expect("open gi after"))
                .expect("read gi acl after")
                .expect(".gitignore ACL MUST be preserved after append");
        assert_eq!(
            gi_acl_after, gi_acl_before,
            "macOS .gitignore ACL bytes MUST be preserved verbatim across append"
        );
    });
}

/// P1-R6-07 & P1-R6-08：
/// - 隔离临时目录创建阶段即为 `0700`，同目录独占临时文件创建阶段即为 `0600`（绝不以 `0666 & ~umask` 暴露窗口）；
/// - `0600` 受限文件经 Hunk Discard 与 `0600` `.gitignore` 经 Append 后权限严格保持 `0600`；
/// - `.gitignore` 权限在首次读取与二次读取之间发生变化时必须触发 `StaleState` 拒绝。
#[test]
fn m12_r7_p1_07_and_08_restricted_0600_files_private_temp_dirs_and_gitignore_mode() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX 0700/0600 权限模式断言仅在 POSIX 执行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 验证 ExclusiveTempDir 创建即为 0700，且 PinnedDirectoryHandle 独占新建临时文件即为 0600
        let priv_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-08-privdir");
        assert_eq!(
            read_posix_mode_octal(priv_dir.path()),
            0o700,
            "ExclusiveTempDir MUST be created directly with mode 0700"
        );
        let pinned = platform::open_pinned_directory_nofollow(priv_dir.path()).expect("pin dir");
        let (_info, tmp_file) = pinned
            .create_child_file_exclusive_nofollow("secret-tmp.tmp")
            .expect("create exclusive temp file");
        drop(tmp_file);
        assert_eq!(
            read_posix_mode_octal(&priv_dir.path().join("secret-tmp.tmp")),
            0o600,
            "create_child_file_exclusive_nofollow MUST create file directly with mode 0600"
        );

        // 2. 验证 0600 受限文件的 Hunk Discard 与 0600 .gitignore 的追加均严格保持 0600（不降级 0644）
        let repo = TempGitRepo::new("turret-m12-r7-p1-07-08-mode", true);
        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("sec-{i:02}\n"));
        }
        repo.write_file("secret.txt", base.as_bytes());
        repo.write_file(".gitignore", b"*.tmp\n");
        repo.git_ok(&["add", "secret.txt", ".gitignore"]);
        repo.git_ok(&["commit", "-m", "feat: seed restricted files"]);

        let mut dirty = String::new();
        let mut expected_after = String::new();
        for i in 1..=20 {
            match i {
                2 => {
                    dirty.push_str("sec-02-h0\n");
                    expected_after.push_str("sec-02\n");
                }
                18 => {
                    dirty.push_str("sec-18-h1\n");
                    expected_after.push_str("sec-18-h1\n");
                }
                _ => {
                    let s = format!("sec-{i:02}\n");
                    dirty.push_str(&s);
                    expected_after.push_str(&s);
                }
            }
        }
        repo.write_file("secret.txt", dirty.as_bytes());
        repo.write_file("new_ignored.log", b"x\n");
        repo.write_file("second_ignored.log", b"y\n");

        platform::set_file_mode(&repo.path().join("secret.txt"), 0o600).expect("chmod 0600 secret");
        platform::set_file_mode(&repo.path().join(".gitignore"), 0o600)
            .expect("chmod 0600 gitignore");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-07-08-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff = read_unstaged_diff(&handle, &snap0, "secret.txt", &repo.env_state).await;
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "secret.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r7-p1-08-secret-hunk".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("hunk discard on 0600 file must succeed");
        assert_eq!(repo.read_file("secret.txt"), expected_after.as_bytes());
        assert_eq!(
            read_posix_mode_octal(&repo.path().join("secret.txt")),
            0o600,
            "0600 file mode MUST be preserved after hunk discard"
        );

        let gi_resp = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "new_ignored.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/new_ignored.log".to_string(),
                operation_id: "op-r7-p1-07-gi-mode".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("append_gitignore on 0600 .gitignore must succeed");
        assert_eq!(
            read_posix_mode_octal(&repo.path().join(".gitignore")),
            0o600,
            "0600 .gitignore mode MUST be preserved (never downgraded to 0644)"
        );

        // 3. P1-R6-07：首次读取与二次复核之间若外部修改 .gitignore 权限，必须被二读复核检测并拒绝 StaleState
        let snap2 = gi_resp.snapshot;
        let gi_path_hook = repo.path().join(".gitignore");
        let err_perm_drift = append_gitignore_with_hooks(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "second_ignored.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/second_ignored.log".to_string(),
                operation_id: "op-r7-p1-07-gi-mode-drift".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
            GitignoreTestHooks {
                before_reread: Some(Box::new(move || {
                    platform::set_file_mode(&gi_path_hook, 0o640)
                        .expect("change .gitignore mode before reread");
                })),
                ..GitignoreTestHooks::default()
            },
        )
        .await
        .expect_err("concurrent .gitignore permission change MUST be detected on reread");
        assert_eq!(err_perm_drift.code, AppErrorCode::StaleState);
        assert_eq!(read_posix_mode_octal(&repo.path().join(".gitignore")), 0o640);
        assert_eq!(repo.read_file(".gitignore"), b"*.tmp\n/new_ignored.log\n");
    });
}

/// P1-R6-09：APFS 上 Index 中存在 Unicode NFC（`café/a.txt`）与 NFD（`cafe\u{0301}/b.txt`）等价父目录时，
/// 批量恢复被删除父目录中的两个已跟踪文件必须复用同一物理重建父目录并全部成功，不再误拒。
#[test]
fn m12_r7_p1_09_apfs_unicode_nfc_nfd_equivalent_parent_dir_batch_discard() {
    if platform::current_platform() != PlatformTarget::MacOs {
        eprintln!("[M12-ENV-UNSUPPORTED] APFS Unicode NFC/NFD 等价目录行为仅在 macOS 执行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p1-09-apfs-nfc-nfd", true);
        // 显式写入两个 blob 并在禁用 precomposeunicode 下把 NFC 与 NFD 两个路径写入真实 Index
        let blob_a_out = repo.git_raw(&["hash-object", "-w", "--stdin"]);
        let _ = blob_a_out;
        repo.write_file("_seed_a.tmp", b"nfc-file-content\n");
        repo.write_file("_seed_b.tmp", b"nfd-file-content\n");
        let oid_a = String::from_utf8(
            repo.git_raw(&["hash-object", "-w", "_seed_a.tmp"]).stdout,
        )
        .expect("utf8 oid_a")
        .trim()
        .to_string();
        let oid_b = String::from_utf8(
            repo.git_raw(&["hash-object", "-w", "_seed_b.tmp"]).stdout,
        )
        .expect("utf8 oid_b")
        .trim()
        .to_string();
        fs::remove_file(repo.path().join("_seed_a.tmp")).expect("rm seed_a");
        fs::remove_file(repo.path().join("_seed_b.tmp")).expect("rm seed_b");

        let nfc_path = "caf\u{00e9}/a.txt";
        let nfd_path = "cafe\u{0301}/b.txt";
        repo.git_ok(&[
            "-c",
            "core.precomposeunicode=false",
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{oid_a},{nfc_path}"),
        ]);
        repo.git_ok(&[
            "-c",
            "core.precomposeunicode=false",
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{oid_b},{nfd_path}"),
        ]);
        repo.git_ok(&["commit", "-m", "feat: commit NFC and NFD sibling paths"]);

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-09-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-09-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let prep = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![nfc_path.to_string(), nfd_path.to_string()],
            },
            None,
        )
        .await
        .expect("prepare batch discard for NFC + NFD equivalent parent dirs must succeed");
        assert_eq!(prep.expected_targets.len(), 2);

        let resp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![nfc_path.to_string(), nfd_path.to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-r7-p1-09-nfc-nfd".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("batch discard on APFS NFC + NFD equivalent parent dirs MUST succeed");

        assert!(!resp.partial_failure, "resp={resp:?}");
        assert_eq!(resp.results.len(), 2);
        assert_eq!(resp.results[0].kind, DiscardFileOutcomeKind::RestoredTracked);
        assert_eq!(resp.results[1].kind, DiscardFileOutcomeKind::RestoredTracked);
        assert_eq!(repo.read_file(nfc_path), b"nfc-file-content\n");
        assert_eq!(repo.read_file(nfd_path), b"nfd-file-content\n");
    });
}

/// P1-R6-10 & P2-R6-01：270 个互不相同的父目录（`d000/f.txt` .. `d269/f.txt`）批量 Discard，
/// 句柄池同时持有的内核目录 FD 严格有界（`<= 64`），在 256 FD 上限下预览与执行绝不耗尽句柄。
#[test]
fn m12_r7_p1_10_batch_discard_270_distinct_parent_dirs_bounded_fd_pool() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p1-10-270dirs", true);
        let mut paths = Vec::with_capacity(270);
        for i in 0..270usize {
            let p = format!("d{i:03}/f.txt");
            repo.write_file(&p, format!("distinct-parent-file-{i:03}\n").as_bytes());
            paths.push(p);
        }

        // 1. 直接验证 PinnedAncestorDirPool 连续打开 270 个不同父目录时活跃 FD 句柄数严格 <= 64
        let canon_root = fs::canonicalize(repo.path()).expect("canonicalize repo");
        let case_sensitive = platform::is_dir_case_sensitive(&canon_root);
        let mut pool = PinnedAncestorDirPool::new(case_sensitive);
        for i in 0..270usize {
            let dir_path = canon_root.join(format!("d{i:03}"));
            let _h = pool
                .get_or_open(&canon_root, &dir_path, &format!("d{i:03}/f.txt"))
                .expect("pool get_or_open must succeed");
            assert!(
                pool.open_handle_count() <= 64,
                "bounded dir pool MUST never hold more than 64 open FDs, got {}",
                pool.open_handle_count()
            );
        }
        assert_eq!(pool.open_handle_count(), 64);

        // 再次回访已被 LRU 淘汰的 d000 必须可重新打开并核验身份一致
        let _reopened = pool
            .get_or_open(&canon_root, &canon_root.join("d000"), "d000/f.txt")
            .expect("evicted d000 must reopen cleanly when identity matches");
        assert!(pool.open_handle_count() <= 64);
        drop(pool);

        // 2. 端到端 270 个不同父目录的正式 prepare -> discard 全部成功
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-10-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-10-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let prep = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: paths.clone(),
            },
            None,
        )
        .await
        .expect("prepare_discard_files for 270 distinct parent dirs must succeed");
        assert_eq!(prep.expected_targets.len(), 270);

        let resp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: paths.clone(),
                expected_targets: prep.expected_targets,
                operation_id: "op-r7-p1-10-270dirs".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("discard_files for 270 distinct parent dirs must succeed without FD exhaustion");
        assert!(!resp.partial_failure);
        assert_eq!(resp.results.len(), 270);
        for (i, item) in resp.results.iter().enumerate() {
            assert_eq!(item.kind, DiscardFileOutcomeKind::TrashedUntracked);
            assert!(
                !repo.path().join(&paths[i]).exists(),
                "d{i:03}/f.txt should be moved to isolated trash"
            );
        }
    });

    // 3. P2-R7-01：在 POSIX 下额外拉起施加真实 `ulimit -n 256`（RLIMIT_NOFILE=256）的子进程重入本用例，
    //    确保 270 个互不相同父目录在真实的 256 FD 资源上限下完成 prepare + discard 且零 EMFILE！
    if std::env::var_os("TURRET_M12_R8_UNDER_256_FD").is_none() {
        if platform::current_platform() == PlatformTarget::Windows {
            eprintln!(
                "[M12-ENV-UNSUPPORTED] Windows 不支持 POSIX ulimit -n 256，跳过 RLIMIT_NOFILE=256 子进程实测"
            );
        } else {
            let current_exe = std::env::current_exe().expect("locate current test binary");
            let out = std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    r#"ulimit -n 256 && cur=$(ulimit -n) && [ "$cur" -le 256 ] && exec "$1" --exact git::cli_writer::tests::m12_wave2a::r7_fixes::m12_r7_p1_10_batch_discard_270_distinct_parent_dirs_bounded_fd_pool --nocapture"#,
                    "sh",
                ])
                .arg(&current_exe)
                .env("TURRET_M12_R8_UNDER_256_FD", "1")
                .output()
                .expect("run 270-dir test under real ulimit -n 256");
            assert!(
                out.status.success(),
                "270 distinct parent dirs MUST succeed under real RLIMIT_NOFILE=256! stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// P1-R6-11：含制表符 TAB 的合法文件名（`a\tb.log` -> `gitraw:6109622e6c6f67`）必须能完成精确 Ignore，
/// 并被真实 `git check-ignore` 精准匹配。
#[test]
fn m12_r7_p1_11_tab_filename_exact_gitignore_roundtrip_and_git_check_ignore() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] Windows 文件系统不允许文件名含 TAB 字符，跳过落盘实测（契约已在 ipc_m12 单测覆盖）");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r7-p1-11-tab-ignore", true);
        let tab_file = "a\tb.log";
        let gitraw_path = "gitraw:6109622e6c6f67";
        repo.write_file(tab_file, b"tab-named-log\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-11-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let resp = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: gitraw_path.to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/a\tb.log".to_string(),
                operation_id: "op-r7-p1-11-tab".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("exact ignore for legal filename containing TAB MUST succeed");
        assert!(!resp.already_present);
        assert_eq!(resp.rule, "/a\tb.log");
        assert_eq!(repo.read_file(".gitignore"), b"/a\tb.log\n");

        let check_out = repo.git_raw(&["check-ignore", "--no-index", "-v", tab_file]);
        assert!(
            check_out.status.success(),
            "git check-ignore must match TAB filename: {}",
            String::from_utf8_lossy(&check_out.stderr)
        );
    });
}

/// P1-R6-12：根进程提前退出、后代仍持有输出管道且无法确认退出时触发取消，
/// 必须保留真实的进程树终止失败错误（`IoError` + `"process-tree termination was incomplete"`），绝不被覆盖为普通 `Cancelled`。
#[test]
fn m12_r7_p1_12_cancel_does_not_mask_unconfirmed_process_tree_exit() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX post-reap PGID 后代进程样本仅在 POSIX 运行");
        return;
    }

    fn wait_pid_file(path: &Path) -> Option<u32> {
        for _ in 0..300 {
            if let Ok(text) = fs::read_to_string(path) {
                if let Ok(parsed) = text.trim().parse::<u32>() {
                    if parsed > 0 {
                        return Some(parsed);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    let tmp = ExclusiveTempDir::new_or_panic("turret-m12-r7-p1-12-cancel-unconfirmed");
    let root_pid_file = tmp.path().join("root.pid");
    let relay_pid_file = tmp.path().join("relay.pid");
    let trigger_file = tmp.path().join("late.trigger");
    let late_pid_file = tmp.path().join("late.pid");

    let root_pid_str = root_pid_file.to_string_lossy().into_owned();
    let relay_pid_str = relay_pid_file.to_string_lossy().into_owned();
    let trigger_str = trigger_file.to_string_lossy().into_owned();
    let late_pid_str = late_pid_file.to_string_lossy().into_owned();

    let cancel = CancellationToken::new();
    let cancel_for_helper = cancel.clone();
    let helper_root_file = root_pid_file.clone();
    let helper_relay_file = relay_pid_file.clone();
    let helper_trigger_file = trigger_file.clone();
    let helper_late_file = late_pid_file.clone();

    let helper = std::thread::spawn(move || -> Result<(u32, u32, u32), String> {
        let root_pid = wait_pid_file(&helper_root_file)
            .ok_or_else(|| "root pid file not written in time".to_string())?;
        let relay_pid = wait_pid_file(&helper_relay_file)
            .ok_or_else(|| "relay pid file not written in time".to_string())?;

        // 等待根进程被提前回收（T_reap 已锁定）
        let mut root_reaped = false;
        for _ in 0..200 {
            if !platform::is_process_alive(root_pid) {
                root_reaped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !root_reaped {
            return Err(format!("root pid {root_pid} was not reaped in time"));
        }

        // 在管道排空窗口中触发晚于 T_reap 的同 PGID 后代进程启动，并在中继退出后触发取消
        std::thread::sleep(Duration::from_millis(80));
        fs::write(&helper_trigger_file, b"go\n")
            .map_err(|err| format!("failed to write trigger file: {err}"))?;
        let late_pid = wait_pid_file(&helper_late_file)
            .ok_or_else(|| "late member pid file not written in time".to_string())?;

        let mut relay_exited = false;
        for _ in 0..200 {
            if !platform::is_process_alive(relay_pid) {
                relay_exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !relay_exited {
            return Err(format!(
                "relay pid {relay_pid} did not exit after spawning late member"
            ));
        }

        // 此时仅剩 post-reap 不可归属后代仍持有 stdout 管道，触发用户取消！
        cancel_for_helper.cancel();
        Ok((root_pid, relay_pid, late_pid))
    });

    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args([
        "-c",
        "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
         printf '%s\\n' \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
         (while [ ! -f \"$3\" ]; do sleep 0.01; done; \
          sleep 15 & lpid=$!; \
          printf '%s\\n' \"$lpid\" > \"$4.tmp\"; mv \"$4.tmp\" \"$4\") & \
         rpid=$!; \
         printf '%s\\n' \"$rpid\" > \"$2.tmp\"; mv \"$2.tmp\" \"$2\"; \
         sleep 0.03; exit 0",
        "_",
        &root_pid_str,
        &relay_pid_str,
        &trigger_str,
        &late_pid_str,
    ]);

    let err = crate::git::state::run_std_command_with_timeout_cancellable(
        cmd,
        Duration::from_secs(10),
        Some(&cancel),
        "p1-r6-12 cancel unconfirmed process-tree exit test",
    )
    .expect_err("cancel with unconfirmed post-reap descendant MUST NOT succeed");

    let helper_res = helper.join().expect("helper thread panicked");
    let (root_pid, _relay_pid, late_pid) = match helper_res {
        Ok(pids) => pids,
        Err(setup_err) => {
            if let Some(rp) = wait_pid_file(&root_pid_file) {
                let _ = platform::terminate_process_tree_step(rp, true);
            }
            panic!("test setup failed: {setup_err}");
        }
    };

    // 清理测试后代进程，绝不残留孤儿
    let _ = platform::terminate_process_tree_step(root_pid, true);
    for _ in 0..40 {
        if !platform::is_process_alive(late_pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(
        err.code,
        AppErrorCode::IoError,
        "unconfirmed process-tree exit on cancel MUST surface IoError (NOT be masked as Cancelled), got: {err:?}"
    );
    assert!(
        err.message
            .contains("process-tree termination was incomplete"),
        "expected incomplete process-tree termination diagnostic, got: {}",
        err.message
    );
}

/// P2-R6-03：POSIX 原子替换前发生元数据/打开/身份核验错误时，必须自动清理已接管的临时文件，绝不残留 `.turret-hunk-discard-*.tmp`。
#[test]
fn m12_r7_p2_03_posix_replace_precheck_error_cleans_temp_file() {
    let dir = ExclusiveTempDir::new_or_panic("turret-m12-r7-p2-03-cleanup");
    let target_path = dir.path().join("target.txt");
    fs::write(&target_path, b"original-target\n").expect("write target");
    let real_target_id = platform::symlink_file_identity(&target_path).expect("target id");

    let pinned = platform::open_pinned_directory_nofollow(dir.path()).expect("pin dir");

    // Case 1：目标文件不存在触发替换前 openat 错误 -> 临时文件必须被清理零残留
    let tmp_name_1 = ".turret-hunk-discard-p203-missing.tmp";
    let (tmp_info_1, mut tmp_file_1) = pinned
        .create_child_file_exclusive_nofollow(tmp_name_1)
        .expect("create tmp 1");
    use std::io::Write;
    tmp_file_1
        .write_all(b"replacement-payload-1\n")
        .expect("write tmp 1");
    let err_missing = pinned
        .replace_existing_child_with_verified_temp_nofollow(
            tmp_name_1,
            tmp_info_1.identity,
            tmp_file_1,
            std::ffi::OsStr::new("does_not_exist.txt"),
            real_target_id,
        )
        .expect_err("missing target must fail before replace");
    let _ = err_missing;
    assert!(
        !dir.path().join(tmp_name_1).exists(),
        "temp file '{tmp_name_1}' MUST be cleaned up on pre-replace open error"
    );

    // Case 2：目标文件身份不匹配触发替换前校验错误 -> 临时文件同样必须被清理且原目标毫发无损
    let tmp_name_2 = ".turret-hunk-discard-p203-mismatch.tmp";
    let (tmp_info_2, mut tmp_file_2) = pinned
        .create_child_file_exclusive_nofollow(tmp_name_2)
        .expect("create tmp 2");
    tmp_file_2
        .write_all(b"replacement-payload-2\n")
        .expect("write tmp 2");
    let wrong_target_id = platform::FileIdentity {
        volume_id: real_target_id.volume_id,
        file_id_high: real_target_id.file_id_high,
        file_id_low: real_target_id.file_id_low.wrapping_add(999),
    };
    let err_mismatch = pinned
        .replace_existing_child_with_verified_temp_nofollow(
            tmp_name_2,
            tmp_info_2.identity,
            tmp_file_2,
            std::ffi::OsStr::new("target.txt"),
            wrong_target_id,
        )
        .expect_err("mismatched target identity must fail before replace");
    assert_eq!(err_mismatch.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(
        !dir.path().join(tmp_name_2).exists(),
        "temp file '{tmp_name_2}' MUST be cleaned up on target identity mismatch"
    );
    assert_eq!(
        fs::read(&target_path).expect("read original target"),
        b"original-target\n"
    );

    // Case 3（P2-R7-01）：直接注入 `tmp_file.metadata()` 普通读取错误 -> 临时文件必须被清理且原目标毫发无损
    let tmp_name_3 = ".turret-hunk-discard-p203-tmp-meta-err.tmp";
    let (tmp_info_3, mut tmp_file_3) = pinned
        .create_child_file_exclusive_nofollow(tmp_name_3)
        .expect("create tmp 3");
    tmp_file_3
        .write_all(b"replacement-payload-3\n")
        .expect("write tmp 3");
    let err_tmp_meta = pinned
        .replace_existing_child_with_verified_temp_nofollow_with_probes_for_test(
            tmp_name_3,
            tmp_info_3.identity,
            tmp_file_3,
            std::ffi::OsStr::new("target.txt"),
            real_target_id,
            |_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "injected tmp_file.metadata() error",
                ))
            },
            std::fs::File::metadata,
        )
        .expect_err("injected tmp_file.metadata() error must fail");
    assert_eq!(err_tmp_meta.kind(), std::io::ErrorKind::Other);
    assert!(
        err_tmp_meta.to_string().contains("tmp_file.metadata()"),
        "expected injected tmp_file.metadata() error, got: {err_tmp_meta}"
    );
    assert!(
        !dir.path().join(tmp_name_3).exists(),
        "temp file '{tmp_name_3}' MUST be cleaned up on tmp_file.metadata() I/O error"
    );
    assert_eq!(
        fs::read(&target_path).expect("read original target after tmp meta err"),
        b"original-target\n"
    );

    // Case 4（P2-R7-01）：直接注入 `target_file.metadata()` 普通读取错误 -> 临时文件必须被清理且原目标毫发无损
    let tmp_name_4 = ".turret-hunk-discard-p203-target-meta-err.tmp";
    let (tmp_info_4, mut tmp_file_4) = pinned
        .create_child_file_exclusive_nofollow(tmp_name_4)
        .expect("create tmp 4");
    tmp_file_4
        .write_all(b"replacement-payload-4\n")
        .expect("write tmp 4");
    let err_target_meta = pinned
        .replace_existing_child_with_verified_temp_nofollow_with_probes_for_test(
            tmp_name_4,
            tmp_info_4.identity,
            tmp_file_4,
            std::ffi::OsStr::new("target.txt"),
            real_target_id,
            std::fs::File::metadata,
            |_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "injected target_file.metadata() error",
                ))
            },
        )
        .expect_err("injected target_file.metadata() error must fail");
    assert_eq!(err_target_meta.kind(), std::io::ErrorKind::Other);
    assert!(
        err_target_meta.to_string().contains("target_file.metadata()"),
        "expected injected target_file.metadata() error, got: {err_target_meta}"
    );
    assert!(
        !dir.path().join(tmp_name_4).exists(),
        "temp file '{tmp_name_4}' MUST be cleaned up on target_file.metadata() I/O error"
    );
    assert_eq!(
        fs::read(&target_path).expect("read original target after target meta err"),
        b"original-target\n"
    );
}

