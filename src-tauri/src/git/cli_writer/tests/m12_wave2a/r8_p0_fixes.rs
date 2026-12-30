//! Wave 2A 第 8 轮独立复审（R7）全部 6 项 P0 定向回归测试（P0-R7-01 ~ P0-R7-06）
//!
//! 严守 D0 测试隔离红线（独立临时根、受控隔离 Git 配置、隔离应用数据与隔离废纸篓、严禁触碰真实废纸篓与触发外部 Hook），零新增平台 `#[cfg]`。

use super::*;
use crate::ai::keychain::KeychainManager;
use crate::commands::repo_discard_files_in_state;
use crate::desktop::mount_isolated_runtime_to_services;
use crate::env_fix::EnvFixState;
use crate::git::cli_writer::discard::resolve_default_trash_target;
use crate::git::cli_writer::hunk::apply_hunk_with_after_temp_prepared_hook;
use crate::git::cli_writer::hunk_discard::HunkDiscardPublishIoInjector;
use crate::ipc::{
    ApplyHunkRequest, DiffBasis, DiffRequest, DiscardFileOutcomeKind, DiscardFilesRequest,
    HunkAction, PrepareDiscardFilesRequest,
};
use crate::platform::{self, ExclusiveTempDir, PlatformTarget, TrashTarget};
use crate::repo_manager::{RepoHandle, RepoManager};
use crate::{prepare_isolated_runtime_from_value, AppState};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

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
            request_id: Some(format!("req-r8-diff-{repo_path}")),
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

async fn read_staged_diff(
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
            basis: DiffBasis::Staged,
            ignore_whitespace: false,
            state_version: snap.state_version,
            index_version: snap.index_version,
            request_id: Some(format!("req-r8-sdiff-{repo_path}")),
            hunk_index: None,
            chunk_index: None,
            commit_oid: None,
            parent_oid: None,
        },
        env_state,
    )
    .await
    .unwrap_or_else(|e| panic!("read staged diff for '{repo_path}' failed: {e}"))
}

/// P0-R7-01：准确区分 `-filter` 与字面 `filter=unset`；行坐标交换自定义过滤器（20 行首尾交换反例，
/// 原文件往返完全一致但单块撤销后第二块 `LOCAL` 在 smudge 下丢失）必须被安全拒绝且工作区原文件逐字节不变，
/// 同时同仓库中真正标为 `-filter` 的文件仍可正常执行单块 Hunk Discard。
#[test]
fn m12_r8_p0_01_filter_unset_row_swap_rejected_safely_while_minus_filter_still_works() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX shell 行交换自定义过滤器夹具仅在 POSIX 运行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p0-01-filter-unset-swap", true);
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);

        // 构造评审报告中的精确行交换 clean/smudge 过滤器脚本：
        // - clean：当首行为 LOCAL 且末行为 MARK 时交换首尾两行（首行变 MARK，末行变 LOCAL）
        // - smudge：当首行为 MARK 时执行逆交换（首行变 LOCAL，末行变 MARK）；否则将末行覆写为 MARK
        // 特点：原始文件（LOCAL/.../MARK）clean->smudge 往返 100% 字节一致！
        // 但仅撤销 Git Diff 第一块（MARK->base）后 smudge 得到 base/.../MARK，使 Git Diff 第二块的 LOCAL 静默消失！
        let filter_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-01-filters");
        let clean_script = filter_dir.path().join("swap_clean.sh");
        let smudge_script = filter_dir.path().join("swap_smudge.sh");
        fs::write(
            &clean_script,
            r#"#!/bin/sh
lines=$(cat)
first=$(printf '%s\n' "$lines" | sed -n '1p')
last=$(printf '%s\n' "$lines" | sed -n '$p')
if [ "$first" = "LOCAL" ] && [ "$last" = "MARK" ]; then
    printf '%s\n' "MARK"
    printf '%s\n' "$lines" | sed '1d;$d'
    printf '%s\n' "LOCAL"
else
    printf '%s\n' "$lines"
fi
"#,
        )
        .expect("write swap_clean.sh");
        fs::write(
            &smudge_script,
            r#"#!/bin/sh
lines=$(cat)
first=$(printf '%s\n' "$lines" | sed -n '1p')
if [ "$first" = "MARK" ]; then
    printf '%s\n' "LOCAL"
    printf '%s\n' "$lines" | sed '1d;$d'
    printf '%s\n' "MARK"
else
    printf '%s\n' "$lines" | sed '$d'
    printf '%s\n' "MARK"
fi
"#,
        )
        .expect("write swap_smudge.sh");
        platform::set_executable_permissions(&clean_script).expect("chmod clean");
        platform::set_executable_permissions(&smudge_script).expect("chmod smudge");

        let clean_cmd = format!("'{}'", clean_script.display());
        let smudge_cmd = format!("'{}'", smudge_script.display());
        // 同时注册给字面名称 `unset` 与具名驱动 `rowswap`（分别验证第一层字面 filter=unset 区分与第二层规范化内容校验）
        repo.git_ok(&["config", "--local", "filter.unset.clean", &clean_cmd]);
        repo.git_ok(&["config", "--local", "filter.unset.smudge", &smudge_cmd]);
        repo.git_ok(&["config", "--local", "filter.rowswap.clean", &clean_cmd]);
        repo.git_ok(&["config", "--local", "filter.rowswap.smudge", &smudge_cmd]);

        repo.write_file(
            ".gitattributes",
            b"swap_unset.txt filter=unset\nswap_named.txt filter=rowswap\nminus_filter.txt -filter\n",
        );

        let mut base = String::from("base\n");
        for i in 2..=19 {
            base.push_str(&format!("mid-{i:02}\n"));
        }
        base.push_str("old\n");

        // Index 内容均为 base / mid-02..mid-19 / old
        repo.write_file("swap_unset.txt", base.as_bytes());
        repo.write_file("swap_named.txt", base.as_bytes());
        repo.write_file("minus_filter.txt", base.as_bytes());
        repo.git_ok(&[
            "add",
            ".gitattributes",
            "swap_unset.txt",
            "swap_named.txt",
            "minus_filter.txt",
        ]);
        repo.git_ok(&["commit", "-m", "feat: seed filter=unset and rowswap fixtures"]);

        // 构造原始工作区文件：首行 LOCAL、末行 MARK（中间 18 行不变）
        let mut wt_swap = String::from("LOCAL\n");
        for i in 2..=19 {
            wt_swap.push_str(&format!("mid-{i:02}\n"));
        }
        wt_swap.push_str("MARK\n");

        // minus_filter.txt 无过滤器，直接改首尾两行产生独立双 Hunk
        let mut wt_minus = String::from("changed-h0\n");
        let mut expected_minus_after_h0 = String::from("base\n");
        for i in 2..=19 {
            let line = format!("mid-{i:02}\n");
            wt_minus.push_str(&line);
            expected_minus_after_h0.push_str(&line);
        }
        wt_minus.push_str("keep-h1\n");
        expected_minus_after_h0.push_str("keep-h1\n");

        repo.write_file("swap_unset.txt", wt_swap.as_bytes());
        repo.write_file("swap_named.txt", wt_swap.as_bytes());
        repo.write_file("minus_filter.txt", wt_minus.as_bytes());

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-01-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 字面 `filter=unset` + filter.unset.*：必须安全拒绝且原文件逐字节完好无损（LOCAL 绝不丢失）
        let diff_unset = read_unstaged_diff(&handle, &snap0, "swap_unset.txt", &repo.env_state).await;
        assert!(
            diff_unset.hunk_count >= 2,
            "swap_unset.txt should expose 2 hunks via clean filter, got {}",
            diff_unset.hunk_count
        );
        let err_unset = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "swap_unset.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_unset.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p0-01-unset".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("literal filter=unset with active filter.unset.* MUST be safely rejected");
        assert_eq!(err_unset.code, AppErrorCode::InvalidInput);
        assert_eq!(
            repo.read_file("swap_unset.txt"),
            wt_swap.as_bytes(),
            "swap_unset.txt MUST remain byte-for-byte intact (LOCAL must NOT be lost)"
        );

        // 2. 具名行交换过滤器 `filter=rowswap`：即使原始文件 clean/smudge 往返完全一致，
        //    第二层规范化内容校验必须检测到 clean(result) 与预期规范化结果不一致并安全拒绝，原文件逐字节保留！
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let diff_named = read_unstaged_diff(&handle, &snap1, "swap_named.txt", &repo.env_state).await;
        assert!(
            diff_named.hunk_count >= 2,
            "swap_named.txt should expose 2 hunks, got {}",
            diff_named.hunk_count
        );
        let err_named = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "swap_named.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_named.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p0-01-rowswap".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("row-swapping custom filter MUST be rejected by normalized content verification");
        assert_eq!(err_named.code, AppErrorCode::InvalidInput);
        assert_eq!(
            repo.read_file("swap_named.txt"),
            wt_swap.as_bytes(),
            "swap_named.txt MUST remain byte-for-byte intact (LOCAL must NOT be lost)"
        );

        // 3. 真正的 `-filter`（尽管同一仓库定义了 filter.unset.*）：必须正常执行单块 Hunk Discard！
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let diff_minus =
            read_unstaged_diff(&handle, &snap2, "minus_filter.txt", &repo.env_state).await;
        assert_eq!(diff_minus.hunk_count, 2);
        let _snap3 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "minus_filter.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_minus.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p0-01-minus-filter".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect("true `-filter` file MUST still support hunk discard even when filter.unset.* exists");
        assert_eq!(
            repo.read_file("minus_filter.txt"),
            expected_minus_after_h0.as_bytes()
        );
    });
}

/// P0-R7-02：整文件恢复附属内容保护补齐：
/// 1) Index 中为符号链接（120000）而工作区被替换为带独立 xattr / ResourceFork 的常规文件 -> 执行前明确拒绝并保留常规文件与附属数据；
/// 2) 仓内符号链接在预览后、确认前被更新自身 xattr（保持链接目标与节点身份不变）-> 确认执行时 `StaleState` 拒绝并保留链接及新 xattr；
/// 3) 带有预先存在自身 xattr 的已跟踪符号链接 -> 整文件恢复前明确拒绝并保留自身 xattr。
#[test]
fn m12_r8_p0_02_file_discard_protects_symlink_index_regular_xattr_and_post_preview_symlink_xattr() {
    if platform::current_platform() != PlatformTarget::MacOs {
        eprintln!("[M12-ENV-UNSUPPORTED] macOS 符号链接自身 xattr 与资源分支回归仅在 macOS 运行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p0-02-xattr-symlink", true);
        repo.write_file("target_a.txt", b"target-a\n");
        repo.write_file("target_b.txt", b"target-b\n");

        // 创建两个已跟踪符号链接：link_to_reg（后续替换为带 xattr 常规文件）和 tracked_sym（后续挂自身 xattr）
        let link_to_reg = repo.path().join("link_to_reg");
        let tracked_sym = repo.path().join("tracked_sym");
        assert!(try_create_test_file_symlink(
            Path::new("target_a.txt"),
            &link_to_reg,
            "link_to_reg"
        ));
        assert!(try_create_test_file_symlink(
            Path::new("target_a.txt"),
            &tracked_sym,
            "tracked_sym"
        ));
        repo.git_ok(&["add", "target_a.txt", "target_b.txt", "link_to_reg", "tracked_sym"]);
        repo.git_ok(&["commit", "-m", "feat: seed symlink index entries"]);

        // 触发一：把 Index mode=120000 的 link_to_reg 替换为带独立 xattr 的常规文件
        fs::remove_file(&link_to_reg).expect("remove tracked symlink");
        fs::write(&link_to_reg, b"precious-regular-replacing-symlink\n")
            .expect("write regular file in place of symlink");
        let st_xattr_reg = std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.turret.test.reg", "keep-me-regular"])
            .arg(&link_to_reg)
            .status()
            .expect("set xattr on regular file");
        assert!(st_xattr_reg.success());

        // 触发二：创建未跟踪仓内符号链接 internal_ut_link，预览后再修改链接自身 xattr
        let internal_ut_link = repo.path().join("internal_ut_link");
        assert!(try_create_test_file_symlink(
            Path::new("target_a.txt"),
            &internal_ut_link,
            "internal_ut_link"
        ));

        // 触发三：修改 tracked_sym 指向 target_b.txt 并给链接自身写入 xattr（-s 不跟随目标）
        fs::remove_file(&tracked_sym).expect("remove tracked_sym");
        assert!(try_create_test_file_symlink(
            Path::new("target_b.txt"),
            &tracked_sym,
            "tracked_sym_dirty"
        ));
        let st_xattr_sym = std::process::Command::new("/usr/bin/xattr")
            .args(["-s", "-w", "com.turret.test.sym", "sym-own-meta"])
            .arg(&tracked_sym)
            .status()
            .expect("set xattr on symlink itself");
        assert!(st_xattr_sym.success());

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-02-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-02-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. Index 120000 符号链接被常规文件+xattr替换：prepare 阶段即明确拒绝，绝不静默丢弃附属数据
        let err_reg_over_sym = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["link_to_reg".to_string()],
            },
            None,
        )
        .await
        .expect_err("regular file with xattr replacing 120000 Index symlink MUST be rejected");
        assert_eq!(err_reg_over_sym.code, AppErrorCode::InvalidInput);
        assert_eq!(
            repo.read_file("link_to_reg"),
            b"precious-regular-replacing-symlink\n"
        );
        let reg_xattrs =
            platform::read_file_xattrs(&fs::File::open(&link_to_reg).expect("open reg"))
                .expect("read reg xattrs");
        assert!(
            reg_xattrs
                .iter()
                .any(|(k, v)| k == b"com.turret.test.reg" && v == b"keep-me-regular"),
            "regular file xattr must remain intact"
        );

        // 2. 符号链接预览后、确认前更新链接自身 xattr（保持链接目标与节点身份完全不变）-> StaleState 拒绝
        let prep_ut_link = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["internal_ut_link".to_string()],
            },
            None,
        )
        .await
        .expect("prepare internal_ut_link before xattr mutation");
        let id_before =
            platform::symlink_file_identity(&internal_ut_link).expect("symlink id before");
        let st_post_sym = std::process::Command::new("/usr/bin/xattr")
            .args(["-s", "-w", "com.turret.post.preview", "added-after-preview"])
            .arg(&internal_ut_link)
            .status()
            .expect("add post-preview xattr on symlink");
        assert!(st_post_sym.success());
        let id_after =
            platform::symlink_file_identity(&internal_ut_link).expect("symlink id after");
        assert_eq!(id_before, id_after, "symlink node identity must stay identical");

        let err_post_sym = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["internal_ut_link".to_string()],
                expected_targets: prep_ut_link.expected_targets,
                operation_id: "op-r8-p0-02-post-sym-xattr".to_string(),
                expected_state_version: prep_ut_link.state_version,
                expected_index_version: prep_ut_link.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("post-preview symlink own xattr mutation MUST be rejected as StaleState");
        assert_eq!(err_post_sym.code, AppErrorCode::StaleState);
        assert!(
            fs::symlink_metadata(&internal_ut_link).is_ok(),
            "symlink must remain in worktree after rejection"
        );
        let sym_xattrs = platform::read_symlink_xattrs_nofollow(&internal_ut_link)
            .expect("read symlink xattrs");
        assert!(
            sym_xattrs
                .iter()
                .any(|(k, v)| k == b"com.turret.post.preview" && v == b"added-after-preview"),
            "post-preview symlink xattr must remain preserved"
        );

        // 3. 已跟踪符号链接自身带有 xattr -> prepare/discard 明确拒绝且不覆盖原符号链接
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let err_tracked_sym = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["tracked_sym".to_string()],
            },
            None,
        )
        .await
        .expect_err("tracked symlink with own xattrs MUST be rejected before restore");
        assert_eq!(err_tracked_sym.code, AppErrorCode::InvalidInput);
        let tracked_sym_xattrs = platform::read_symlink_xattrs_nofollow(&tracked_sym)
            .expect("read tracked_sym xattrs");
        assert!(
            tracked_sym_xattrs
                .iter()
                .any(|(k, v)| k == b"com.turret.test.sym" && v == b"sym-own-meta"),
            "tracked symlink own xattr must remain preserved"
        );
    });
}

/// P0-R7-03：普通无 xattr/ACL 已跟踪常规文件统一走隔离检出、完整写入、刷盘再原子替换：
/// 1) 注入部分写入 `ENOSPC` / `EDQUOT` I/O 错误 -> 原工作区字节 100% 保留、同目录无残留临时文件；
/// 2) 必需 smudge 驱动失败 -> 原工作区字节 100% 保留；
/// 3) 批量两文件第 2 项部分写入失败 -> 保持 P1-05 部分失败回执语义且第 2 项原字节完整保留。
#[test]
fn m12_r8_p0_03_plain_file_discard_preserves_original_on_io_error_and_smudge_failure_with_partial_receipts(
) {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p0-03-plain-isolated-restore", true);
        let base_a = "base-plain-alpha-".repeat(32);
        let base_b = "base-plain-beta-".repeat(32);
        repo.write_file("a.txt", base_a.as_bytes());
        repo.write_file("b.txt", base_b.as_bytes());
        repo.write_file("smudge_fail.txt", b"committed-smudge-base\n");
        repo.git_ok(&["add", "a.txt", "b.txt", "smudge_fail.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed plain tracked files"]);

        let dirty_a = b"precious-dirty-a-must-survive-enospc\n";
        let dirty_b = b"precious-dirty-b-must-survive-edquot\n";
        let dirty_smudge = b"precious-dirty-smudge-must-survive\n";
        repo.write_file("a.txt", dirty_a);
        repo.write_file("b.txt", dirty_b);
        repo.write_file("smudge_fail.txt", dirty_smudge);

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-03-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-03-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 单文件（无 xattr、无 ACL）在隔离写入临时文件 16 字节后注入 ENOSPC 错误 -> 原文件字节 100% 完整保留，无临时残留
        let prep_a = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare a.txt");
        let err_enospc = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                expected_targets: prep_a.expected_targets,
                operation_id: "op-r8-p0-03-enospc".to_string(),
                expected_state_version: prep_a.state_version,
                expected_index_version: prep_a.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                inject_restore_publish_io_error_at_tracked_item: Some((
                    0,
                    HunkDiscardPublishIoInjector {
                        fail_after_bytes: 16,
                        make_error: Box::new(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::StorageFull,
                                "injected ENOSPC during isolated restore copy",
                            )
                        }),
                    },
                )),
                ..Default::default()
            },
        )
        .await
        .expect_err("ENOSPC during plain file isolated restore must fail");
        assert_eq!(err_enospc.code, AppErrorCode::IoError);
        assert_eq!(
            repo.read_file("a.txt"),
            dirty_a,
            "original worktree bytes of plain file MUST be 100% preserved on ENOSPC"
        );
        for entry in fs::read_dir(repo.path()).expect("read repo root") {
            let name = entry.expect("entry").file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".turret-discard-restore-"),
                "temp restore file must be cleaned up on ENOSPC, found: {name}"
            );
        }

        // 2. 批量 [a.txt, b.txt] 中第 2 项注入 EDQUOT -> a.txt 恢复成功并在 results 中记录，b.txt 进 pending_paths 且原字节完好
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let prep_batch = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["a.txt".to_string(), "b.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare batch");
        let partial_resp = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["a.txt".to_string(), "b.txt".to_string()],
                expected_targets: prep_batch.expected_targets,
                operation_id: "op-r8-p0-03-partial-edquot".to_string(),
                expected_state_version: prep_batch.state_version,
                expected_index_version: prep_batch.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                inject_restore_publish_io_error_at_tracked_item: Some((
                    1,
                    HunkDiscardPublishIoInjector {
                        fail_after_bytes: 8,
                        make_error: Box::new(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "injected EDQUOT/EACCES on second tracked file",
                            )
                        }),
                    },
                )),
                ..Default::default()
            },
        )
        .await
        .expect("batch partial failure must return structured partial_failure receipt");
        assert!(partial_resp.partial_failure);
        assert_eq!(partial_resp.results.len(), 1);
        assert_eq!(partial_resp.results[0].repo_path, "a.txt");
        assert_eq!(partial_resp.results[0].kind, DiscardFileOutcomeKind::RestoredTracked);
        assert_eq!(partial_resp.pending_paths.len(), 1);
        assert_eq!(partial_resp.pending_paths[0].repo_path, "b.txt");
        assert_eq!(partial_resp.pending_paths[0].reason, "Failed");
        assert_eq!(repo.read_file("a.txt"), base_a.as_bytes());
        assert_eq!(
            repo.read_file("b.txt"),
            dirty_b,
            "second file original worktree bytes MUST survive partial batch I/O failure"
        );

        // 3. 必需 smudge 过滤器执行失败 -> 隔离检出失败，原工作区文件字节 100% 完整保留
        if platform::current_platform() != PlatformTarget::Windows {
            repo.write_file(".gitattributes", b"smudge_fail.txt filter=faildrv\n");
            repo.git_ok(&["config", "--local", "filter.faildrv.clean", "cat"]);
            repo.git_ok(&["config", "--local", "filter.faildrv.smudge", "exit 1"]);
            repo.git_ok(&["config", "--local", "filter.faildrv.required", "true"]);

            let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
            let prep_smudge = prepare_discard_files(
                &handle,
                PrepareDiscardFilesRequest {
                    repo_id: snap2.repo_id.clone(),
                    paths: vec!["smudge_fail.txt".to_string()],
                },
                None,
            )
            .await
            .expect("prepare smudge_fail.txt");
            let err_smudge = discard_files_with_trash_target(
                &handle,
                DiscardFilesRequest {
                    repo_id: snap2.repo_id.clone(),
                    paths: vec!["smudge_fail.txt".to_string()],
                    expected_targets: prep_smudge.expected_targets,
                    operation_id: "op-r8-p0-03-smudge-fail".to_string(),
                    expected_state_version: prep_smudge.state_version,
                    expected_index_version: prep_smudge.index_version,
                },
                TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
                None,
            )
            .await
            .expect_err("required smudge failure MUST fail restore");
            assert!(
                matches!(err_smudge.code, AppErrorCode::GitCliFailed | AppErrorCode::IoError),
                "unexpected smudge failure code: {err_smudge:?}"
            );
            assert_eq!(
                repo.read_file("smudge_fail.txt"),
                dirty_smudge,
                "original worktree file MUST remain intact when required smudge fails"
            );
        }
    });
}

/// P0-R7-04：隔离准备耗时阶段（检出、复制、元数据写回与刷盘完成之后、原子替换之前），
/// 编辑器以**原 inode 就地保存**新增内容 -> 整文件恢复与 Hunk Discard 两条路径均必须检测到正文变化、
/// 返回 `StaleState` 并完整保留编辑器最新保存结果。
#[test]
fn m12_r8_p0_04_isolated_prep_barrier_detects_in_place_editor_save_on_file_and_hunk_discard() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p0-04-prep-barrier", true);
        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("line-{i:02}\n"));
        }
        repo.write_file("whole.txt", base.as_bytes());
        repo.write_file("hunk.txt", base.as_bytes());
        repo.git_ok(&["add", "whole.txt", "hunk.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed prep barrier fixtures"]);

        let mut dirty_hunk = String::new();
        for i in 1..=20 {
            if i == 2 {
                dirty_hunk.push_str("line-02-edited\n");
            } else {
                dirty_hunk.push_str(&format!("line-{i:02}\n"));
            }
        }
        repo.write_file("whole.txt", b"whole-dirty-before-prep\n");
        repo.write_file("hunk.txt", dirty_hunk.as_bytes());

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-04-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-04-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 整文件恢复：在 after_restore_temp_prepared 屏障处以原 inode 就地覆盖保存新内容
        let whole_path = repo.path().join("whole.txt");
        let whole_id_before = platform::symlink_file_identity(&whole_path).expect("whole id");
        let editor_save_whole = b"EDITOR-IN-PLACE-NEW-SAVE-DURING-PREP\n";
        let whole_path_for_hook = whole_path.clone();
        let prep_whole = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["whole.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare whole.txt");
        let err_whole = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["whole.txt".to_string()],
                expected_targets: prep_whole.expected_targets,
                operation_id: "op-r8-p0-04-whole".to_string(),
                expected_state_version: prep_whole.state_version,
                expected_index_version: prep_whole.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                after_restore_temp_prepared: Some(Arc::new(move |_| {
                    let mut f = fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&whole_path_for_hook)
                        .expect("open whole.txt in place");
                    f.write_all(editor_save_whole).expect("write editor save");
                    f.sync_all().expect("sync editor save");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("in-place editor save during slow whole-file prep MUST fail StaleState");
        assert_eq!(err_whole.code, AppErrorCode::StaleState);
        assert_eq!(
            platform::symlink_file_identity(&whole_path).expect("whole id after"),
            whole_id_before,
            "editor save kept exact same inode"
        );
        assert_eq!(
            repo.read_file("whole.txt"),
            editor_save_whole,
            "whole.txt editor save completed during prep MUST NOT be overwritten"
        );

        // 2. Hunk Discard：在 after_temp_prepared 屏障处以原 inode 就地保存新增未选内容
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let hunk_path = repo.path().join("hunk.txt");
        let hunk_id_before = platform::symlink_file_identity(&hunk_path).expect("hunk id");
        let mut editor_save_hunk = dirty_hunk.clone();
        editor_save_hunk.push_str("EDITOR-APPENDED-IN-PLACE-LINE\n");
        let editor_save_hunk_bytes = editor_save_hunk.into_bytes();
        let bytes_for_hook = editor_save_hunk_bytes.clone();
        let hunk_path_for_hook = hunk_path.clone();

        let diff_hunk = read_unstaged_diff(&handle, &snap1, "hunk.txt", &repo.env_state).await;
        let err_hunk = apply_hunk_with_after_temp_prepared_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "hunk.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_hunk.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p0-04-hunk".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            Some(Box::new(move || {
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&hunk_path_for_hook)
                    .expect("open hunk.txt in place");
                f.write_all(&bytes_for_hook).expect("write hunk editor save");
                f.sync_all().expect("sync hunk editor save");
            })),
        )
        .await
        .expect_err("in-place editor save during slow hunk prep MUST fail StaleState");
        assert_eq!(err_hunk.code, AppErrorCode::StaleState);
        assert_eq!(
            platform::symlink_file_identity(&hunk_path).expect("hunk id after"),
            hunk_id_before,
            "hunk editor save kept exact same inode"
        );
        assert_eq!(
            repo.read_file("hunk.txt"),
            editor_save_hunk_bytes,
            "hunk.txt editor save completed during prep MUST NOT be overwritten"
        );
    });
}

/// P0-R7-05：独立构造的 `AppState::with_data_dir` 与 `RepoManager::new_with_data_dir` 自动启用 D0 隔离：
/// Stage、Unstage（`git apply --cached`）、整文件恢复（含 `Missing` 走 `git restore --worktree`）与状态探测
/// 一律禁用外部 `core.hooksPath` 与外部 `core.fsmonitor`，且测试全程绝不主动触发外部 Hook。
#[test]
fn m12_r8_p0_05_isolated_instances_block_external_hooks_and_state_probe_disables_fsmonitor() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX shell 外部 Hook 与 fsmonitor 哨兵验证仅在 POSIX 运行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p0-05-d0-hooks-fsmon", true);
        repo.write_file("stage_me.txt", b"line-1\nline-2\nline-3\n");
        repo.write_file("restore_missing.txt", b"missing-base\n");
        repo.git_ok(&["add", "stage_me.txt", "restore_missing.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed d0 hooks and fsmonitor fixture"]);

        // 在仓库外布置外部 Hook（post-index-change）与外部 fsmonitor 脚本；仅配置不执行！
        let ext_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-05-ext");
        let ext_hooks_dir = ext_dir.path().join("ext-hooks");
        fs::create_dir_all(&ext_hooks_dir).expect("mkdir ext-hooks");
        let ext_hook_marker = ext_dir.path().join("ext-hook.ran");
        let ext_hook_script = ext_hooks_dir.join("post-index-change");
        fs::write(
            &ext_hook_script,
            format!(
                "#!/bin/sh\necho fired >> '{}'\nexit 0\n",
                ext_hook_marker.display()
            ),
        )
        .expect("write ext post-index-change");
        platform::set_executable_permissions(&ext_hook_script).expect("chmod ext hook");

        let ext_fsmon_marker = ext_dir.path().join("ext-fsmon.ran");
        let ext_fsmon_script = ext_dir.path().join("evil-fsmonitor.sh");
        fs::write(
            &ext_fsmon_script,
            format!(
                "#!/bin/sh\necho fsmon >> '{}'\nprintf '\\0'\nexit 0\n",
                ext_fsmon_marker.display()
            ),
        )
        .expect("write ext fsmonitor");
        platform::set_executable_permissions(&ext_fsmon_script).expect("chmod ext fsmon");

        repo.git_ok(&[
            "config",
            "--local",
            "core.hooksPath",
            ext_hooks_dir.to_str().expect("utf8 hooks path"),
        ]);
        repo.git_ok(&[
            "config",
            "--local",
            "core.fsmonitor",
            ext_fsmon_script.to_str().expect("utf8 fsmon path"),
        ]);

        // 改动 stage_me.txt 并删除 restore_missing.txt（使整文件恢复走 git restore --worktree 分支）
        repo.write_file("stage_me.txt", b"line-1-staged\nline-2\nline-3\n");
        fs::remove_file(repo.path().join("restore_missing.txt")).expect("delete restore_missing.txt");

        // 1. AppState::with_data_dir 构造实例必须自动启用 D0 隔离
        let data_dir_1 = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-05-app-data");
        let app_state = AppState::with_data_dir(data_dir_1.path());
        assert!(
            app_state.env_fix.is_d0_isolated(),
            "AppState::with_data_dir MUST enable D0 isolation on EnvFixState"
        );
        let snap0 = app_state
            .open_repo(repo.path())
            .await
            .expect("open repo via AppState::with_data_dir");
        let handle = app_state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("get handle");

        // 1a. Hunk Stage（git apply --cached）不得触发外部 post-index-change 或 fsmonitor
        let udiff = read_unstaged_diff(&handle, &snap0, "stage_me.txt", &app_state.env_fix).await;
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "stage_me.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: udiff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p0-05-stage".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("Hunk Stage in AppState::with_data_dir must succeed");

        // 1b. Hunk Unstage（git apply --cached --reverse）不得触发外部 Hook 或 fsmonitor
        let sdiff = read_staged_diff(&handle, &snap1, "stage_me.txt", &app_state.env_fix).await;
        let snap2 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "stage_me.txt".to_string(),
                basis: DiffBasis::Staged,
                action: HunkAction::Unstage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: sdiff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p0-05-unstage".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("Hunk Unstage in AppState::with_data_dir must succeed");

        // 1c. 整文件恢复（含 Missing 走 git restore --worktree 分支）不得触发外部 Hook 或 fsmonitor
        let prep_missing = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["restore_missing.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare restore_missing.txt");
        let _discard_resp = repo_discard_files_in_state(
            &app_state,
            DiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["restore_missing.txt".to_string()],
                expected_targets: prep_missing.expected_targets,
                operation_id: "op-r8-p0-05-restore-missing".to_string(),
                expected_state_version: prep_missing.state_version,
                expected_index_version: prep_missing.index_version,
            },
        )
        .await
        .expect("restore missing file in AppState::with_data_dir must succeed");
        assert_eq!(repo.read_file("restore_missing.txt"), b"missing-base\n");

        // 2. RepoManager::new_with_data_dir 构造实例必须自动启用 D0 隔离，且 state 探针禁用外部 fsmonitor
        let data_dir_2 = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-05-mgr-data");
        let mgr2 = RepoManager::new_with_data_dir(EnvFixState::new(), data_dir_2.path());
        assert!(
            mgr2.env_state().is_d0_isolated(),
            "RepoManager::new_with_data_dir MUST enable D0 isolation on EnvFixState"
        );
        let probe = crate::git::state::probe_repo_state_with_env_overrides_and_cancel(
            repo.path(),
            mgr2.env_state(),
            &mgr2.git_env_overrides(),
            None,
        )
        .expect("state probe must succeed");
        assert!(probe.has_unstaged_changes);

        // 静态核对脚本本身真实可执行（绝不运行外部 Hook/fsmonitor），并断言哨兵全程零生成
        assert!(ext_hook_script.is_file());
        assert!(platform::is_git_executable_mode(
            &fs::symlink_metadata(&ext_hook_script).expect("stat ext hook")
        ));
        assert!(ext_fsmon_script.is_file());
        assert!(platform::is_git_executable_mode(
            &fs::symlink_metadata(&ext_fsmon_script).expect("stat ext fsmon")
        ));
        assert!(
            !ext_hook_marker.exists(),
            "external core.hooksPath hook MUST NEVER execute under AppState::with_data_dir / RepoManager::new_with_data_dir"
        );
        assert!(
            !ext_fsmon_marker.exists(),
            "external core.fsmonitor MUST NEVER execute during state probe or write commands"
        );

        let _ = app_state.close_repo(&snap0.repo_id).await;
    });
}

/// P0-R7-06：纯废纸篓路由与隔离服务挂载回归（严禁触碰真实 `~/.Trash`）：
/// 1) `AppState::new` + `mount_isolated_runtime_to_services`（未初始化进程全局隔离槽位）必须将废纸篓严格路由至 `iso.trash_dir`；
/// 2) 正式 `repo_discard_files_in_state` 将未跟踪文件移入 `iso.trash_dir`，显式传入 `TrashTarget::System` 被 fail-closed 拒绝；
/// 3) 仅启用了 `EnvFixState::configure_isolation` 却未绑定可信隔离废纸篓目录的实例，必须 fail-closed 返回错误，绝不回落 `TrashTarget::System`。
#[test]
fn m12_r8_p0_06_mounted_isolated_services_route_trash_to_isolated_dir_and_fail_closed() {
    let rt = build_test_rt();
    rt.block_on(async {
        let tmp = ExclusiveTempDir::new_or_panic("turret-m12-r8-p0-06-trash-route");
        let iso_root = tmp.path().join("iso-root");
        let iso = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
            .expect("prepare isolated runtime")
            .expect("Some iso");

        // 场景 1：AppState::new + mount_isolated_runtime_to_services（不依赖进程全局隔离槽位）
        let mounted_env = EnvFixState::new();
        let mounted_state = AppState::new(mounted_env.clone());
        let mounted_kc = KeychainManager::new_default();
        mount_isolated_runtime_to_services(
            &iso,
            &mounted_env,
            &mounted_state.repo_manager,
            &mounted_state.watcher_registry,
            &mounted_kc,
        )
        .expect("mount isolated runtime to services");

        let resolved_app = mounted_state
            .resolve_trash_target()
            .expect("mounted isolated AppState must resolve isolated trash dir");
        assert_eq!(
            resolved_app,
            TrashTarget::IsolatedDir(iso.trash_dir.clone()),
            "mounted isolated AppState MUST route trash strictly to iso.trash_dir (never System)"
        );

        let repo = TempGitRepo::new("turret-m12-r8-p0-06-repo", true);
        repo.write_file("seed.txt", b"seed\n");
        repo.git_ok(&["add", "seed.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed"]);
        repo.write_file("untracked_isolated.txt", b"must-go-to-iso-trash\n");

        let snap = mounted_state
            .open_repo(repo.path())
            .await
            .expect("open repo in mounted isolated state");
        let handle = mounted_state
            .repo_manager
            .get_handle(&snap.repo_id)
            .expect("get handle");

        let resolved_handle = resolve_default_trash_target(&handle)
            .expect("mounted handle must resolve isolated trash dir");
        assert_eq!(
            resolved_handle,
            TrashTarget::IsolatedDir(iso.trash_dir.clone()),
            "RepoHandle opened from mounted RepoManager MUST route default trash to iso.trash_dir"
        );

        // 正式 IPC 入口丢弃未跟踪文件 -> 必须落入 iso.trash_dir
        let prep = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["untracked_isolated.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare untracked_isolated.txt");

        // 场景 2：显式传入 TrashTarget::System 给该隔离句柄必须 fail-closed 拒绝且保留原文件
        let sys_err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["untracked_isolated.txt".to_string()],
                expected_targets: prep.expected_targets.clone(),
                operation_id: "op-r8-p0-06-forbid-system".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
            TrashTarget::System,
            None,
        )
        .await
        .expect_err("mounted isolated handle MUST reject TrashTarget::System");
        assert_eq!(sys_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            repo.read_file("untracked_isolated.txt"),
            b"must-go-to-iso-trash\n"
        );

        // 重新刷新并走正式 repo_discard_files_in_state -> 精准落入 iso.trash_dir
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let prep2 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["untracked_isolated.txt".to_string()],
            },
            None,
        )
        .await
        .expect("re-prepare untracked_isolated.txt");
        let resp = repo_discard_files_in_state(
            &mounted_state,
            DiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["untracked_isolated.txt".to_string()],
                expected_targets: prep2.expected_targets,
                operation_id: "op-r8-p0-06-ipc-trash".to_string(),
                expected_state_version: prep2.state_version,
                expected_index_version: prep2.index_version,
            },
        )
        .await
        .expect("formal IPC discard in mounted isolated state must succeed");
        assert_eq!(resp.results.len(), 1);
        let trashed_path = resp.results[0]
            .trashed_path
            .as_deref()
            .expect("isolated trash must return trashed_path");
        let canon_iso_trash = fs::canonicalize(&iso.trash_dir).expect("canon iso trash");
        let canon_trashed = fs::canonicalize(trashed_path).expect("canon trashed");
        assert!(
            canon_trashed.starts_with(&canon_iso_trash),
            "trashed file '{}' MUST reside inside iso.trash_dir '{}'",
            canon_trashed.display(),
            canon_iso_trash.display()
        );
        assert_eq!(
            fs::read(&canon_trashed).expect("read trashed bytes"),
            b"must-go-to-iso-trash\n"
        );

        // 场景 3：仅配置了 EnvFixState::configure_isolation 却未绑定可信隔离废纸篓目录 -> 纯路由断言必须 fail-closed 拒绝，绝不回落 System
        let unbound_env = EnvFixState::new();
        unbound_env.configure_isolation(iso.git_env_overrides());
        let unbound_state = AppState::new(unbound_env);
        let unbound_err = unbound_state
            .resolve_trash_target()
            .expect_err("isolated EnvFixState without bound trash dir MUST fail-closed (never System)");
        assert_eq!(unbound_err.code, AppErrorCode::InvalidInput);

        let _ = mounted_state.close_repo(&snap.repo_id).await;
    });
}
