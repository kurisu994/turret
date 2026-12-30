//! Wave 2A 第 8 轮独立复审（R7）全部 8 项 P1 与 P2 代码项定向回归测试（P1-R7-01 ~ P1-R7-08, P2-R7-02 ~ P2-R7-04）
//!
//! 严守 D0 测试隔离红线（独立临时根、受控隔离 Git 配置、隔离应用数据与隔离废纸篓、严禁触碰真实废纸篓与触发外部 Hook），零新增平台 `#[cfg]`。

use super::*;
use crate::env_fix::{CancellationToken, EnvFixState};
use crate::git::cli_writer::hunk::apply_hunk_with_after_temp_prepared_hook;
use crate::git::cli_writer::hunk_discard::HunkDiscardPublishIoInjector;
use crate::ipc::{
    AppendGitignoreRequest, ApplyHunkRequest, DiffBasis, DiffRequest, DiscardFilesRequest,
    DiscardTargetKind, HunkAction, IgnoreRuleMode, PrepareDiscardFilesRequest,
};
use crate::platform::{self, ExclusiveTempDir, PlatformTarget, TrashTarget};
use crate::repo_manager::RepoHandle;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn read_posix_mode_octal(path: &Path) -> u32 {
    let out = match platform::current_platform() {
        PlatformTarget::MacOs => std::process::Command::new("/usr/bin/stat")
            .args(["-f", "%Lp"])
            .arg(path)
            .output()
            .expect("stat -f %Lp"),
        PlatformTarget::Linux => std::process::Command::new("/usr/bin/stat")
            .args(["-c", "%a"])
            .arg(path)
            .output()
            .expect("stat -c %a"),
        PlatformTarget::Windows => panic!("read_posix_mode_octal called on Windows"),
    };
    assert!(
        out.status.success(),
        "stat failed on '{}': {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    u32::from_str_radix(&raw, 8)
        .unwrap_or_else(|e| panic!("invalid octal mode '{raw}' for '{}': {e}", path.display()))
}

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
            request_id: Some(format!("req-r8-p1-diff-{repo_path}")),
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

/// P1-R7-01：准备凭据包含 128-bit 跨进程随机 nonce（`prep-<32hex>-<session>-<prep>`）：
/// 模拟正常重启（进程 A 预览 Missing 跟踪文件 -> 退出 -> 外部更新 Index blob 保持 Missing -> 进程 B 打开并重新预览），
/// 即使计数器/版本巧合重演，进程 A 的旧确认提交给进程 B 也绝不可复用（必须被 `StaleState` 拒绝），
/// 而前端仅凭 `prepare_discard_files` 返回值即可构造合法请求完成混合批次执行。
#[test]
fn m12_r8_p1_01_process_restart_nonce_blocks_missing_target_replay_across_instances() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p1-01-restart-nonce", true);
        repo.write_file("gone.txt", b"index-blob-v1\n");
        repo.write_file("keep.txt", b"keep-base\n");
        repo.git_ok(&["add", "gone.txt", "keep.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed missing file restart fixture"]);
        fs::remove_file(repo.path().join("gone.txt")).expect("delete gone.txt");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-01-trash");
        let data_dir_a = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-01-data-a");
        let data_dir_b = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-01-data-b");

        // 进程 A 首次打开并预览 Missing 目标
        let prep_a = {
            let mgr_a = repo.new_isolated_manager(data_dir_a.path());
            let (handle_a, snap_a) = mgr_a
                .open_repo_handle(repo.path(), None)
                .await
                .expect("process A open");
            assert_eq!((snap_a.state_version, snap_a.index_version), (1, 1));
            let prep = prepare_discard_files(
                &handle_a,
                PrepareDiscardFilesRequest {
                    repo_id: snap_a.repo_id.clone(),
                    paths: vec!["gone.txt".to_string()],
                },
                None,
            )
            .await
            .expect("process A prepare");
            assert_eq!(prep.expected_targets[0].kind, DiscardTargetKind::Missing);
            crate::ipc::validate_discard_files_request(&DiscardFilesRequest {
                repo_id: prep.repo_id.clone(),
                paths: vec!["gone.txt".to_string()],
                expected_targets: prep.expected_targets.clone(),
                operation_id: "op-a-valid-shape".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            })
            .expect("process A prepare output must satisfy strict IPC validation");
            prep
        };

        // 进程 A 退出后，外部更新 Index 中 gone.txt 的 blob 内容，但保持工作区仍为 Missing
        repo.write_file("gone.txt", b"new-index-blob-v2-unconfirmed\n");
        repo.git_ok(&["add", "gone.txt"]);
        fs::remove_file(repo.path().join("gone.txt")).expect("keep gone.txt missing");

        // 进程 B 独立启动并首次打开同仓（版本再次从 (1, 1) 开始）并预览 gone.txt 但尚未确认
        let mgr_b = repo.new_isolated_manager(data_dir_b.path());
        let (handle_b, snap_b) = mgr_b
            .open_repo_handle(repo.path(), None)
            .await
            .expect("process B open");
        assert_eq!(snap_b.repo_id, prep_a.repo_id);
        assert_eq!((snap_b.state_version, snap_b.index_version), (1, 1));

        let prep_b = prepare_discard_files(
            &handle_b,
            PrepareDiscardFilesRequest {
                repo_id: snap_b.repo_id.clone(),
                paths: vec!["gone.txt".to_string()],
            },
            None,
        )
        .await
        .expect("process B prepare");

        let tok_a = &prep_a.expected_targets[0].preparation_token;
        let tok_b = &prep_b.expected_targets[0].preparation_token;
        let parts_a: Vec<&str> = tok_a.split('-').collect();
        let parts_b: Vec<&str> = tok_b.split('-').collect();
        assert_eq!(parts_a.len(), 4, "token A must have 4 segments: {tok_a}");
        assert_eq!(parts_b.len(), 4, "token B must have 4 segments: {tok_b}");
        assert_eq!(parts_a[1].len(), 32, "nonce A must be 32 hex chars");
        assert_eq!(parts_b[1].len(), 32, "nonce B must be 32 hex chars");
        assert_ne!(
            parts_a[1], parts_b[1],
            "each prepare MUST have a fresh random 128-bit nonce across restarts"
        );

        // 即使伪造进程重启后 session/prep 计数器碰巧与进程 B 完全一致，进程 A 的随机 nonce 也绝不可碰撞！
        let mut replay_same_counters = prep_a.expected_targets.clone();
        replay_same_counters[0].preparation_token =
            format!("prep-{}-{}-{}", parts_a[1], parts_b[2], parts_b[3]);
        let replay_err = discard_files_with_trash_target(
            &handle_b,
            DiscardFilesRequest {
                repo_id: snap_b.repo_id.clone(),
                paths: vec!["gone.txt".to_string()],
                expected_targets: replay_same_counters,
                operation_id: "op-r8-p1-01-replay-from-a".to_string(),
                expected_state_version: prep_a.state_version,
                expected_index_version: prep_a.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("old confirmation from process A MUST be rejected by process B");
        assert_eq!(replay_err.code, AppErrorCode::StaleState);
        assert!(
            !repo.path().join("gone.txt").exists(),
            "unconfirmed v2 Index blob must NOT be restored by process A replay"
        );

        // 进程 B 重新预览混合批次（Missing tracked + untracked）仅凭 prepare 返回值即可成功执行
        repo.write_file("fresh_untracked.txt", b"ut-payload\n");
        let snap_mix = handle_b.refresh_snapshot(None).await.expect("refresh mix");
        let prep_mix = prepare_discard_files(
            &handle_b,
            PrepareDiscardFilesRequest {
                repo_id: snap_mix.repo_id.clone(),
                paths: vec!["gone.txt".to_string(), "fresh_untracked.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare mixed batch");
        let mix_req = DiscardFilesRequest {
            repo_id: prep_mix.repo_id.clone(),
            paths: prep_mix
                .expected_targets
                .iter()
                .map(|t| t.repo_path.clone())
                .collect(),
            expected_targets: prep_mix.expected_targets.clone(),
            operation_id: "op-r8-p1-01-mix-ok".to_string(),
            expected_state_version: prep_mix.state_version,
            expected_index_version: prep_mix.index_version,
        };
        crate::ipc::validate_discard_files_request(&mix_req)
            .expect("request built solely from prepare response must validate");
        let mix_resp = discard_files_with_trash_target(
            &handle_b,
            mix_req,
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("mixed batch from process B prepare must succeed");
        assert!(!mix_resp.partial_failure);
        assert_eq!(repo.read_file("gone.txt"), b"new-index-blob-v2-unconfirmed\n");
        assert!(!repo.path().join("fresh_untracked.txt").exists());
    });
}

/// P1-R7-02：对根目录 `.gitattributes` 与嵌套目录 `sub/.gitattributes` 本身执行单块 Hunk Discard 必须成功，
/// 不再因沙盒重复独占创建属性文件遭遇 `AlreadyExists`。
#[test]
fn m12_r8_p1_02_hunk_discard_on_root_and_nested_gitattributes_succeeds() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p1-02-gitattributes-self", true);
        let mut base_attr = String::new();
        for i in 1..=20 {
            base_attr.push_str(&format!("*.ext{i:02} text\n"));
        }
        repo.write_file(".gitattributes", base_attr.as_bytes());
        repo.write_file("sub/.gitattributes", base_attr.as_bytes());
        repo.git_ok(&["add", ".gitattributes", "sub/.gitattributes"]);
        repo.git_ok(&["commit", "-m", "feat: seed root and nested .gitattributes"]);

        let mut dirty_attr = String::new();
        let mut expected_after_h0 = String::new();
        for i in 1..=20 {
            match i {
                2 => {
                    dirty_attr.push_str("*.ext02 text eol=lf\n");
                    expected_after_h0.push_str("*.ext02 text\n");
                }
                18 => {
                    dirty_attr.push_str("*.ext18 text eol=crlf\n");
                    expected_after_h0.push_str("*.ext18 text eol=crlf\n");
                }
                _ => {
                    let s = format!("*.ext{i:02} text\n");
                    dirty_attr.push_str(&s);
                    expected_after_h0.push_str(&s);
                }
            }
        }
        repo.write_file(".gitattributes", dirty_attr.as_bytes());
        repo.write_file("sub/.gitattributes", dirty_attr.as_bytes());

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-02-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 根目录 `.gitattributes` 单块 Discard
        let diff_root =
            read_unstaged_diff(&handle, &snap0, ".gitattributes", &repo.env_state).await;
        assert_eq!(diff_root.hunk_count, 2);
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: ".gitattributes".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_root.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p1-02-root".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("root .gitattributes hunk discard MUST succeed");
        assert_eq!(repo.read_file(".gitattributes"), expected_after_h0.as_bytes());

        // 2. 嵌套 `sub/.gitattributes` 单块 Discard
        let diff_sub =
            read_unstaged_diff(&handle, &snap1, "sub/.gitattributes", &repo.env_state).await;
        assert_eq!(diff_sub.hunk_count, 2);
        let _snap2 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "sub/.gitattributes".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_sub.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p1-02-nested".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("nested sub/.gitattributes hunk discard MUST succeed");
        assert_eq!(
            repo.read_file("sub/.gitattributes"),
            expected_after_h0.as_bytes()
        );
    });
}

/// P1-R7-03：工作区整目录删除导致 `.gitattributes` 缺失时，反向创建已删除文件必须回退读取 Index 中的有效 `.gitattributes`，
/// 保证恢复出的文件换行（CRLF/LF）与真实 Git 一致；工作区 `.gitattributes` 存在时继续优先使用工作区属性。
#[test]
fn m12_r8_p1_03_hunk_discard_recreate_falls_back_to_index_gitattributes_on_deleted_dir() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p1-03-index-attrs-fallback", true);
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        repo.write_file("dir/.gitattributes", b"*.txt text eol=crlf\n");
        repo.write_file("dir/sub/.gitattributes", b"*.dat text eol=crlf\n");
        repo.write_file("dir/a.txt", b"alpha\r\nbeta\r\n");
        repo.write_file("dir/sub/b.dat", b"one\r\ntwo\r\n");
        repo.write_file("wt_attr/.gitattributes", b"*.txt text eol=crlf\n");
        repo.write_file("wt_attr/c.txt", b"foo\r\nbar\r\n");
        repo.git_ok(&[
            "add",
            "dir/.gitattributes",
            "dir/sub/.gitattributes",
            "dir/a.txt",
            "dir/sub/b.dat",
            "wt_attr/.gitattributes",
            "wt_attr/c.txt",
        ]);
        repo.git_ok(&["commit", "-m", "feat: seed index gitattributes fallback fixture"]);

        // 1. 整目录删除 dir/（工作区中 dir/.gitattributes 与 dir/sub/.gitattributes 全部缺失，仅 Index 中存在）
        fs::remove_dir_all(repo.path().join("dir")).expect("delete entire dir/");
        // 2. wt_attr/ 中保留工作区 .gitattributes 但修改为 eol=lf，删除 wt_attr/c.txt
        repo.write_file("wt_attr/.gitattributes", b"*.txt text eol=lf\n");
        fs::remove_file(repo.path().join("wt_attr/c.txt")).expect("delete wt_attr/c.txt");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-03-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 撤销 dir/a.txt 删除 Hunk -> 回退读取 Index 中 dir/.gitattributes -> 必须恢复为 CRLF！
        let diff_a = read_unstaged_diff(&handle, &snap0, "dir/a.txt", &repo.env_state).await;
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "dir/a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_a.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p1-03-dir-a".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("recreate dir/a.txt with Index .gitattributes fallback must succeed");
        assert_eq!(
            repo.read_file("dir/a.txt"),
            b"alpha\r\nbeta\r\n",
            "recreated dir/a.txt MUST preserve CRLF from Index dir/.gitattributes"
        );

        // 撤销深层嵌套 dir/sub/b.dat 删除 Hunk -> 回退读取 Index 中 dir/sub/.gitattributes -> 必须恢复为 CRLF！
        let diff_b = read_unstaged_diff(&handle, &snap1, "dir/sub/b.dat", &repo.env_state).await;
        let snap2 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "dir/sub/b.dat".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_b.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p1-03-dir-sub-b".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("recreate dir/sub/b.dat with nested Index .gitattributes fallback must succeed");
        assert_eq!(
            repo.read_file("dir/sub/b.dat"),
            b"one\r\ntwo\r\n",
            "recreated dir/sub/b.dat MUST preserve CRLF from Index dir/sub/.gitattributes"
        );

        // 撤销 wt_attr/c.txt 删除 Hunk -> 工作区 wt_attr/.gitattributes 存在且为 eol=lf，优先按工作区规则恢复为 LF！
        let diff_c = read_unstaged_diff(&handle, &snap2, "wt_attr/c.txt", &repo.env_state).await;
        let _snap3 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "wt_attr/c.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_c.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p1-03-wt-attr-c".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect("recreate wt_attr/c.txt with worktree .gitattributes must succeed");
        assert_eq!(
            repo.read_file("wt_attr/c.txt"),
            b"foo\nbar\n",
            "worktree .gitattributes (eol=lf) MUST take precedence over Index when present"
        );
    });
}

/// P1-R7-04：macOS 父目录具有 `file_inherit` ACL、原文件为 `0600` 且无显式 ACL 时，
/// Hunk Discard、`.gitignore` 替换与整文件恢复三条路径替换后必须显式清除继承 ACL（`read_file_acl == Ok(None)`）并保留 `0600`；
/// 同时验证 `classify_darwin_acl_entry_probe` 遇错时 fail-closed 不视为空 ACL。
#[test]
fn m12_r8_p1_04_macos_clears_inherited_parent_acl_when_original_file_had_none() {
    // 1. 跨平台纯函数回归：macOS `acl_get_entry` 非零时的 fail-closed 分类校验
    assert!(
        platform::classify_darwin_acl_entry_probe(0, None)
            .expect("rc == 0 means ACL entry exists")
    );
    assert!(
        !platform::classify_darwin_acl_entry_probe(-1, Some("!#acl 1\n"))
            .expect("empty !#acl header is valid empty ACL")
    );
    assert!(
        platform::classify_darwin_acl_entry_probe(-1, None).is_err(),
        "None text probe (acl_to_text error) MUST fail-closed"
    );
    assert!(
        platform::classify_darwin_acl_entry_probe(
            -1,
            Some("!#acl 1\ngroup:ABCDEFAB-CDEF-ABCD-EFAB-CDEF0000000C:everyone:12:allow:read\n")
        )
        .is_err(),
        "non-empty ACL text when acl_get_entry failed MUST fail-closed"
    );
    assert!(
        platform::classify_darwin_acl_entry_probe(-1, Some("malformed")).is_err(),
        "unexpected ACL text header MUST fail-closed"
    );

    if platform::current_platform() != PlatformTarget::MacOs {
        eprintln!("[M12-ENV-UNSUPPORTED] macOS file_inherit ACL 清除回归仅在 macOS 运行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p1-04-clear-inherited-acl", true);
        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("line-{i:02}\n"));
        }
        repo.write_file("hunk_priv.txt", base.as_bytes());
        repo.write_file("whole_priv.txt", b"whole-priv-base\n");
        repo.write_file(".gitignore", b"*.tmp\n");
        repo.git_ok(&["add", "hunk_priv.txt", "whole_priv.txt", ".gitignore"]);
        repo.git_ok(&["commit", "-m", "feat: seed private 0600 files without ACL"]);

        // 修改两个已跟踪文件并制造一个待忽略的未跟踪文件
        let mut dirty_hunk = String::new();
        for i in 1..=20 {
            if i == 2 {
                dirty_hunk.push_str("line-02-dirty\n");
            } else {
                dirty_hunk.push_str(&format!("line-{i:02}\n"));
            }
        }
        repo.write_file("hunk_priv.txt", dirty_hunk.as_bytes());
        repo.write_file("whole_priv.txt", b"whole-priv-dirty\n");
        repo.write_file("secret.log", b"ignore-me\n");

        // 将三个原文件设为严格 0600 且显式清除自身 ACL，然后给父目录（仓库根）加 `file_inherit` 授权 ACL
        for name in ["hunk_priv.txt", "whole_priv.txt", ".gitignore"] {
            let p = repo.path().join(name);
            platform::set_file_mode(&p, 0o600).expect("chmod 0600");
            let _ = std::process::Command::new("/bin/chmod")
                .args(["-N"])
                .arg(&p)
                .status();
            let f = fs::File::open(&p).expect("open file");
            assert_eq!(
                platform::read_file_acl(&f).expect("read initial acl"),
                None,
                "precondition: '{name}' must initially have NO ACL"
            );
        }

        let chmod_acl = std::process::Command::new("/bin/chmod")
            .args(["+a", "group:everyone allow read,file_inherit"])
            .arg(repo.path())
            .output()
            .expect("apply file_inherit ACL on repo root");
        assert!(
            chmod_acl.status.success(),
            "macOS chmod +a file_inherit must succeed: {}",
            String::from_utf8_lossy(&chmod_acl.stderr)
        );
        struct ClearRepoAcl<'a>(&'a Path);
        impl Drop for ClearRepoAcl<'_> {
            fn drop(&mut self) {
                let _ = std::process::Command::new("/bin/chmod")
                    .args(["-N"])
                    .arg(self.0)
                    .status();
            }
        }
        let _clear_guard = ClearRepoAcl(repo.path());

        // 确认在此父目录下直接新建普通文件确实会继承 ACL（防假绿）
        let probe_inherited = repo.path().join(".probe-inherit-check");
        {
            let f = fs::File::create(&probe_inherited).expect("create probe");
            assert!(
                platform::read_file_acl(&f)
                    .expect("read probe acl")
                    .is_some(),
                "control check: newly created file in parent dir MUST inherit file_inherit ACL"
            );
        }
        fs::remove_file(&probe_inherited).expect("cleanup probe");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-04-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-04-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 路径 A：Hunk Discard
        let diff_h = read_unstaged_diff(&handle, &snap0, "hunk_priv.txt", &repo.env_state).await;
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "hunk_priv.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_h.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p1-04-hunk".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("hunk discard under file_inherit parent must succeed");
        let f_hunk = fs::File::open(repo.path().join("hunk_priv.txt")).expect("open hunk_priv");
        assert_eq!(
            platform::read_file_acl(&f_hunk).expect("read hunk_priv acl"),
            None,
            "Hunk Discard MUST clear inherited parent ACL when original file had None"
        );
        assert_eq!(read_posix_mode_octal(&repo.path().join("hunk_priv.txt")), 0o600);

        // 路径 B：`.gitignore` 追加替换
        let resp_ig = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "secret.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/secret.log".to_string(),
                operation_id: "op-r8-p1-04-gitignore".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("append_gitignore under file_inherit parent must succeed");
        let f_ig = fs::File::open(repo.path().join(".gitignore")).expect("open .gitignore");
        assert_eq!(
            platform::read_file_acl(&f_ig).expect("read .gitignore acl"),
            None,
            ".gitignore replace MUST clear inherited parent ACL when original file had None"
        );
        assert_eq!(read_posix_mode_octal(&repo.path().join(".gitignore")), 0o600);

        // 路径 C：整文件 Discard
        let prep_whole = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: resp_ig.snapshot.repo_id.clone(),
                paths: vec!["whole_priv.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare whole_priv.txt");
        let _resp_whole = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: resp_ig.snapshot.repo_id.clone(),
                paths: vec!["whole_priv.txt".to_string()],
                expected_targets: prep_whole.expected_targets,
                operation_id: "op-r8-p1-04-whole".to_string(),
                expected_state_version: prep_whole.state_version,
                expected_index_version: prep_whole.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("whole-file discard under file_inherit parent must succeed");
        let f_whole = fs::File::open(repo.path().join("whole_priv.txt")).expect("open whole_priv");
        assert_eq!(
            platform::read_file_acl(&f_whole).expect("read whole_priv acl"),
            None,
            "Whole-file Discard MUST clear inherited parent ACL when original file had None"
        );
        assert_eq!(read_posix_mode_octal(&repo.path().join("whole_priv.txt")), 0o600);
    });
}

/// P1-R7-05：整文件恢复严格保留原文件的非 Git 权限位（如 `0600` / `0640` / 带 xattr），
/// 仅按 Index 模式与 `core.filemode` 调整执行位，绝不因隔离检出 umask 放宽为 `0644`。
#[test]
fn m12_r8_p1_05_file_discard_preserves_0600_0640_xattr_and_executable_modes() {
    // 1. 跨平台纯函数矩阵核验（P1-R7-05 / P1-R8-05：不隐式改变组/其他用户执行位）
    assert_eq!(platform::compute_restored_posix_mode(0o600, false, true), 0o600);
    assert_eq!(platform::compute_restored_posix_mode(0o640, false, true), 0o640);
    assert_eq!(platform::compute_restored_posix_mode(0o600, true, true), 0o700);
    assert_eq!(platform::compute_restored_posix_mode(0o640, true, true), 0o740);
    assert_eq!(platform::compute_restored_posix_mode(0o740, true, true), 0o740);
    assert_eq!(platform::compute_restored_posix_mode(0o711, true, true), 0o711);
    assert_eq!(platform::compute_restored_posix_mode(0o750, true, true), 0o750);
    assert_eq!(platform::compute_restored_posix_mode(0o751, true, true), 0o751);
    assert_eq!(platform::compute_restored_posix_mode(0o755, false, true), 0o644);
    assert_eq!(platform::compute_restored_posix_mode(0o600, true, false), 0o600);
    assert_eq!(platform::compute_restored_posix_mode(0o700, false, false), 0o700);

    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX 0600/0640 权限位落盘验证仅在 POSIX 运行");
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p1-05-mode-preserve", true);
        repo.git_ok(&["config", "--local", "core.filemode", "true"]);
        repo.write_file("priv600.txt", b"base-600\n");
        repo.write_file("priv600_xattr.txt", b"base-600-xattr\n");
        repo.write_file("priv640.txt", b"base-640\n");
        repo.write_file("exec_priv.sh", b"#!/bin/sh\necho base\n");
        repo.write_file("nonexec_from_exec.txt", b"base-nonexec\n");
        platform::set_file_mode(&repo.path().join("exec_priv.sh"), 0o755).expect("chmod +x");
        repo.git_ok(&[
            "add",
            "priv600.txt",
            "priv600_xattr.txt",
            "priv640.txt",
            "exec_priv.sh",
            "nonexec_from_exec.txt",
        ]);
        repo.git_ok(&["commit", "-m", "feat: seed mode preservation fixtures"]);

        // 修改正文并设置严格私有权限：0600、0600+xattr、0640、0600(Index=100755)、0755(Index=100644)
        repo.write_file("priv600.txt", b"dirty-600\n");
        repo.write_file("priv600_xattr.txt", b"dirty-600-xattr\n");
        repo.write_file("priv640.txt", b"dirty-640\n");
        repo.write_file("exec_priv.sh", b"#!/bin/sh\necho dirty\n");
        repo.write_file("nonexec_from_exec.txt", b"dirty-nonexec\n");

        platform::set_file_mode(&repo.path().join("priv600.txt"), 0o600).expect("chmod 600");
        platform::set_file_mode(&repo.path().join("priv600_xattr.txt"), 0o600).expect("chmod 600");
        platform::set_file_mode(&repo.path().join("priv640.txt"), 0o640).expect("chmod 640");
        platform::set_file_mode(&repo.path().join("exec_priv.sh"), 0o600).expect("chmod 600");
        platform::set_file_mode(&repo.path().join("nonexec_from_exec.txt"), 0o755)
            .expect("chmod 755");

        if platform::current_platform() == PlatformTarget::MacOs {
            let st = std::process::Command::new("/usr/bin/xattr")
                .args(["-w", "com.turret.priv", "keep-secret-xattr"])
                .arg(repo.path().join("priv600_xattr.txt"))
                .status()
                .expect("set xattr");
            assert!(st.success());
        }

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-05-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-05-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let paths = vec![
            "priv600.txt".to_string(),
            "priv600_xattr.txt".to_string(),
            "priv640.txt".to_string(),
            "exec_priv.sh".to_string(),
            "nonexec_from_exec.txt".to_string(),
        ];
        let prep = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: paths.clone(),
            },
            None,
        )
        .await
        .expect("prepare mode batch");
        let resp = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths,
                expected_targets: prep.expected_targets,
                operation_id: "op-r8-p1-05-modes".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("discard mode batch must succeed");
        assert!(!resp.partial_failure);

        assert_eq!(read_posix_mode_octal(&repo.path().join("priv600.txt")), 0o600);
        assert_eq!(
            read_posix_mode_octal(&repo.path().join("priv600_xattr.txt")),
            0o600
        );
        assert_eq!(read_posix_mode_octal(&repo.path().join("priv640.txt")), 0o640);
        assert_eq!(
            read_posix_mode_octal(&repo.path().join("exec_priv.sh")),
            0o700,
            "0600 file with Index 100755 MUST become 0700 without opening group/other bits"
        );
        assert_eq!(
            read_posix_mode_octal(&repo.path().join("nonexec_from_exec.txt")),
            0o644
        );
        if platform::current_platform() == PlatformTarget::MacOs {
            let xattrs = platform::read_file_xattrs(
                &fs::File::open(repo.path().join("priv600_xattr.txt")).expect("open xattr"),
            )
            .expect("read xattr");
            assert!(xattrs
                .iter()
                .any(|(k, v)| k == b"com.turret.priv" && v == b"keep-secret-xattr"));
        }

        // core.filemode=false 时，0600 文件即使 Index 为 100755 也必须保持 0600
        repo.git_ok(&["config", "--local", "core.filemode", "false"]);
        repo.write_file("exec_priv.sh", b"#!/bin/sh\necho dirty-no-filemode\n");
        platform::set_file_mode(&repo.path().join("exec_priv.sh"), 0o600).expect("chmod 600");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let prep_no_fm = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["exec_priv.sh".to_string()],
            },
            None,
        )
        .await
        .expect("prepare core.filemode=false");
        let _ = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["exec_priv.sh".to_string()],
                expected_targets: prep_no_fm.expected_targets,
                operation_id: "op-r8-p1-05-no-fm".to_string(),
                expected_state_version: prep_no_fm.state_version,
                expected_index_version: prep_no_fm.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("discard under core.filemode=false");
        assert_eq!(read_posix_mode_octal(&repo.path().join("exec_priv.sh")), 0o600);
    });
}

/// P1-R7-06：临时副本在创建完成、写入第 1 字节之前即完成私有权限与继承 ACL 隔离（macOS 实测 + Windows Protected DACL SDDL 纯函数核验）。
#[test]
fn m12_r8_p1_06_temp_file_and_dir_isolated_at_creation_before_first_byte_and_windows_sddl_unit() {
    // 1. Windows Protected DACL SDDL 构造与核验纯函数（全平台运行）
    let sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
    let file_sddl = platform::build_windows_private_dacl_sddl(sid, false).expect("file sddl");
    let dir_sddl = platform::build_windows_private_dacl_sddl(sid, true).expect("dir sddl");
    assert_eq!(file_sddl, format!("D:P(A;;FA;;;{sid})"));
    assert_eq!(dir_sddl, format!("D:P(A;OICI;FA;;;{sid})"));
    platform::verify_windows_private_dacl_sddl(&file_sddl, sid).expect("verify file sddl");
    platform::verify_windows_private_dacl_sddl(&dir_sddl, sid).expect("verify dir sddl");
    platform::verify_windows_private_dacl_sddl(&format!("D:PAI(A;;FA;;;{sid})"), sid)
        .expect("verify protected AI sddl");

    for bad_sddl in [
        format!("D:(A;;FA;;;{sid})"),                                // 缺少 P（SE_DACL_PROTECTED）
        format!("D:P(A;ID;FA;;;{sid})"),                             // 含继承标记 ID
        format!("D:P(A;;FA;;;{sid})(A;;FR;;;WD)"),                   // 含 Everyone (WD)
        format!("D:P(A;;FA;;;{sid})(A;;FR;;;AU)"),                   // 含 Authenticated Users (AU)
        format!("D:P(A;;FA;;;{sid})(A;;FR;;;BU)"),                   // 含 Builtin Users (BU)
        "D:P".to_string(),                                           // 空 DACL
        "D:P(A;;FA;;;S-1-5-21-999-999-999-500)".to_string(),         // 非当前用户 SID
    ] {
        assert!(
            platform::verify_windows_private_dacl_sddl(&bad_sddl, sid).is_err(),
            "bad Windows DACL SDDL '{bad_sddl}' MUST be rejected"
        );
    }

    // 2. macOS 实测：在带 `file_inherit` + `directory_inherit` 的共享父目录下，
    //    create_private_file_new / create_child_file_exclusive_nofollow / create_private_dir_exclusive
    //    在写入第 1 字节之前就已经清除继承 ACL 并锁定 0600/0700！
    if platform::current_platform() != PlatformTarget::MacOs {
        eprintln!("[M12-ENV-UNSUPPORTED] macOS 共享目录继承 ACL 创建前隔离实测仅在 macOS 运行");
        return;
    }

    let shared_parent = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-06-shared");
    let st = std::process::Command::new("/bin/chmod")
        .args(["+a", "group:everyone allow read,file_inherit,directory_inherit"])
        .arg(shared_parent.path())
        .output()
        .expect("chmod +a on shared parent");
    assert!(
        st.status.success(),
        "chmod +a on shared parent must succeed: {}",
        String::from_utf8_lossy(&st.stderr)
    );
    struct ClearAcl<'a>(&'a Path);
    impl Drop for ClearAcl<'_> {
        fn drop(&mut self) {
            let _ = std::process::Command::new("/bin/chmod")
                .args(["-N"])
                .arg(self.0)
                .status();
        }
    }
    let _clear = ClearAcl(shared_parent.path());

    // 2a. create_private_file_new
    let priv_file_path = shared_parent.path().join("priv-before-write.tmp");
    let priv_file =
        platform::create_private_file_new(&priv_file_path).expect("create_private_file_new");
    assert_eq!(priv_file.metadata().expect("meta").len(), 0);
    assert_eq!(
        platform::read_file_acl(&priv_file).expect("read acl before first byte"),
        None,
        "create_private_file_new MUST strip inherited ACL BEFORE writing first byte"
    );
    assert_eq!(read_posix_mode_octal(&priv_file_path), 0o600);
    drop(priv_file);

    // 2b. PinnedDirectoryHandle::create_child_file_exclusive_nofollow
    let pinned = platform::open_pinned_directory_nofollow(shared_parent.path()).expect("pin");
    let (_info, child_file) = pinned
        .create_child_file_exclusive_nofollow("pinned-priv-before-write.tmp")
        .expect("create_child_file_exclusive_nofollow");
    assert_eq!(child_file.metadata().expect("meta").len(), 0);
    assert_eq!(
        platform::read_file_acl(&child_file).expect("read pinned child acl before first byte"),
        None,
        "create_child_file_exclusive_nofollow MUST strip inherited ACL BEFORE writing first byte"
    );
    assert_eq!(
        read_posix_mode_octal(&shared_parent.path().join("pinned-priv-before-write.tmp")),
        0o600
    );
    drop(child_file);

    // 2c. create_private_dir_exclusive
    let priv_dir_path = shared_parent.path().join("priv-dir-exclusive");
    platform::create_private_dir_exclusive(&priv_dir_path).expect("create_private_dir_exclusive");
    let dir_f = fs::File::open(&priv_dir_path).expect("open priv dir");
    assert_eq!(
        platform::read_file_acl(&dir_f).expect("read priv dir acl"),
        None,
        "create_private_dir_exclusive MUST strip inherited ACL immediately upon creation"
    );
    assert_eq!(read_posix_mode_octal(&priv_dir_path), 0o700);
}

/// P1-R7-07：reftable / `.invalid` 仓库回退到 Git CLI 读取 HEAD 时必须透传取消令牌，
/// 并且当 HEAD CLI 子进程出现后代进程树退出未确认/终止失败时，外层绝不能用 `Cancelled` 掩盖真实 `IoError`！
#[test]
fn m12_r8_p1_07_head_cli_fallback_propagates_cancel_and_never_masks_termination_failure() {
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX HEAD CLI 回退后代进程样本仅在 POSIX 运行");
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

    let tmp = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-07-head-cli-cancel");
    let repo = TempGitRepo::new("turret-m12-r8-p1-07-repo", true);
    repo.write_file("a.txt", b"hello\n");
    repo.git_ok(&["add", "a.txt"]);
    repo.git_ok(&["commit", "-m", "feat: seed head fallback repo"]);
    // 创建 `.git/reftable` 目录强制触发 `probe_head_via_git_cli`（与 reftable 仓库走完全一致的 HEAD CLI 回退路径）
    fs::create_dir_all(repo.path().join(".git").join("reftable")).expect("mkdir .git/reftable");

    let fake_bin = tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("mkdir fake-bin");
    let fake_git = fake_bin.join("git");
    let root_pid_file = tmp.path().join("root.pid");
    let relay_pid_file = tmp.path().join("relay.pid");
    let trigger_file = tmp.path().join("late.trigger");
    let late_pid_file = tmp.path().join("late.pid");

    // 包装假 git：收到 `symbolic-ref` 时按 post-reap 不可归属后代协议运行，制造进程树退出未确认场景
    fs::write(
        &fake_git,
        format!(
            "#!/bin/sh\n\
             case \"$*\" in\n\
               *symbolic-ref*)\n\
                 unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE\n\
                 printf '%s\\n' \"$$\" > '{root}.tmp'; mv '{root}.tmp' '{root}'\n\
                 (while [ ! -f '{trig}' ]; do sleep 0.01; done; sleep 15 & lpid=$!; printf '%s\\n' \"$lpid\" > '{late}.tmp'; mv '{late}.tmp' '{late}') &\n\
                 rpid=$!\n\
                 printf '%s\\n' \"$rpid\" > '{relay}.tmp'; mv '{relay}.tmp' '{relay}'\n\
                 sleep 0.03; exit 0\n\
                 ;;\n\
               *)\n\
                 exit 0\n\
                 ;;\n\
             esac\n",
            root = root_pid_file.display(),
            relay = relay_pid_file.display(),
            trig = trigger_file.display(),
            late = late_pid_file.display(),
        ),
    )
    .expect("write fake git wrapper");
    platform::set_executable_permissions(&fake_git).expect("chmod fake git");

    let env_state = EnvFixState::new_with_initial_system_path(fake_bin.as_os_str().to_os_string());
    env_state.configure_isolation(repo.isolated_git_envs());

    let cancel = CancellationToken::new();
    let cancel_for_helper = cancel.clone();
    let helper_root = root_pid_file.clone();
    let helper_relay = relay_pid_file.clone();
    let helper_trigger = trigger_file.clone();
    let helper_late = late_pid_file.clone();

    let helper = std::thread::spawn(move || -> Result<(u32, u32), String> {
        let root_pid = wait_pid_file(&helper_root).ok_or("root pid not written")?;
        let relay_pid = wait_pid_file(&helper_relay).ok_or("relay pid not written")?;
        for _ in 0..200 {
            if !platform::is_process_alive(root_pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(80));
        fs::write(&helper_trigger, b"go\n").map_err(|e| e.to_string())?;
        let late_pid = wait_pid_file(&helper_late).ok_or("late pid not written")?;
        for _ in 0..200 {
            if !platform::is_process_alive(relay_pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel_for_helper.cancel();
        Ok((root_pid, late_pid))
    });

    let err = crate::git::state::probe_repo_state_with_env_overrides_and_cancel(
        repo.path(),
        &env_state,
        &[],
        Some(&cancel),
    )
    .expect_err("HEAD CLI fallback with unconfirmed post-reap descendant must fail");

    let (root_pid, late_pid) = helper
        .join()
        .expect("helper joined")
        .expect("helper setup ok");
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
        "P1-R7-07: HEAD CLI fallback termination failure MUST surface IoError (NOT masked as Cancelled), got: {err:?}"
    );
    assert!(
        err.message
            .contains("process-tree termination was incomplete"),
        "expected process-tree termination incomplete diagnostic, got: {}",
        err.message
    );
}

/// P1-R7-08：整文件恢复（含带独立 xattr 及普通文件）在元数据写回与刷盘完成后、原子替换移交前，
/// 必须再次检查取消令牌与仓库会话关闭状态，防止已取消或已关闭会话的替换静默落盘。
#[test]
fn m12_r8_p1_08_file_discard_checks_cancel_and_session_close_after_temp_prep_before_replace() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p1-08-late-cancel-close", true);
        repo.write_file("cancel_me.txt", b"base-cancel\n");
        repo.write_file("close_me.txt", b"base-close\n");
        repo.git_ok(&["add", "cancel_me.txt", "close_me.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed late cancel/close fixtures"]);

        repo.write_file("cancel_me.txt", b"dirty-cancel-must-stay\n");
        repo.write_file("close_me.txt", b"dirty-close-must-stay\n");
        if platform::current_platform() == PlatformTarget::MacOs {
            let st = std::process::Command::new("/usr/bin/xattr")
                .args(["-w", "com.turret.late", "keep-xattr-on-cancel"])
                .arg(repo.path().join("cancel_me.txt"))
                .status()
                .expect("set xattr");
            assert!(st.success());
        }

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-08-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p1-08-data");
        let manager = Arc::new(repo.new_isolated_manager(data_dir.path()));
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 场景 1：在 after_restore_temp_prepared 屏障处取消操作 -> 返回 Cancelled，原文件与 xattr 完好无损
        let cancel = CancellationToken::new();
        let cancel_for_hook = cancel.clone();
        let prep_cancel = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["cancel_me.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare cancel_me.txt");
        let err_cancel = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["cancel_me.txt".to_string()],
                expected_targets: prep_cancel.expected_targets,
                operation_id: "op-r8-p1-08-cancel".to_string(),
                expected_state_version: prep_cancel.state_version,
                expected_index_version: prep_cancel.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            Some(&cancel),
            DiscardTestHooks {
                after_restore_temp_prepared: Some(Arc::new(move |_| {
                    cancel_for_hook.cancel();
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("cancel after metadata writeback & sync_all MUST abort before atomic replace");
        assert_eq!(err_cancel.code, AppErrorCode::Cancelled);
        assert_eq!(repo.read_file("cancel_me.txt"), b"dirty-cancel-must-stay\n");

        // 场景 2：在 after_restore_temp_prepared 屏障处关闭仓库会话 -> 返回 StaleState，原文件完好无损
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let prep_close = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["close_me.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare close_me.txt");
        let mgr_for_close = Arc::clone(&manager);
        let repo_id_for_close = snap1.repo_id.clone();
        let err_close = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["close_me.txt".to_string()],
                expected_targets: prep_close.expected_targets,
                operation_id: "op-r8-p1-08-close".to_string(),
                expected_state_version: prep_close.state_version,
                expected_index_version: prep_close.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                after_restore_temp_prepared: Some(Arc::new(move |_| {
                    let close_mgr = Arc::clone(&mgr_for_close);
                    let rid = repo_id_for_close.clone();
                    let t = std::thread::spawn(move || {
                        let _ = close_mgr.close_repo(&rid);
                    });
                    t.join().expect("close_repo thread joined");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("closing repo session after sync_all MUST abort before atomic replace");
        assert_eq!(err_close.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("close_me.txt"), b"dirty-close-must-stay\n");
    });
}

/// P2-R7-02：大批量 Discard（200 个已跟踪修改文件 + 30 个未跟踪目录）使用 O(N) 快照索引与延迟构造剩余项，
/// 正确执行并准确输出部分失败时的剩余未处理列表。
#[test]
fn m12_r8_p2_02_batch_discard_lookup_index_and_lazy_remaining_handles_large_batch_cleanly() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p2-02-linear-batch", true);
        let mut tracked_paths = Vec::with_capacity(200);
        for i in 0..200usize {
            let p = format!("t/f{i:03}.txt");
            repo.write_file(&p, format!("base-{i:03}\n").as_bytes());
            tracked_paths.push(p);
        }
        repo.git_ok(&["add", "t"]);
        repo.git_ok(&["commit", "-m", "feat: seed 200 tracked files"]);

        for (i, p) in tracked_paths.iter().enumerate() {
            repo.write_file(p, format!("dirty-{i:03}\n").as_bytes());
        }
        let mut all_paths = tracked_paths.clone();
        for j in 0..30usize {
            let dir_name = format!("u_dir_{j:02}");
            repo.write_file(&format!("{dir_name}/item.txt"), b"untracked\n");
            all_paths.push(dir_name);
        }

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p2-02-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p2-02-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let prep = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: all_paths.clone(),
            },
            None,
        )
        .await
        .expect("prepare 230 paths via O(N) lookup index");
        assert_eq!(prep.expected_targets.len(), 230);

        // 在第 5 个已跟踪项注入失败 -> 验证延迟构造的 pending_paths 精确包含剩余 195 个已跟踪 + 30 个未跟踪 = 225 项
        let resp = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: all_paths,
                expected_targets: prep.expected_targets,
                operation_id: "op-r8-p2-02-partial".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                inject_restore_publish_io_error_at_tracked_item: Some((
                    5,
                    HunkDiscardPublishIoInjector {
                        fail_after_bytes: 0,
                        make_error: Box::new(|| {
                            std::io::Error::new(std::io::ErrorKind::StorageFull, "injected stop at 5")
                        }),
                    },
                )),
                ..Default::default()
            },
        )
        .await
        .expect("partial batch response");
        assert!(resp.partial_failure);
        assert_eq!(resp.results.len(), 5);
        assert_eq!(resp.pending_paths.len(), 225);
        assert_eq!(resp.pending_paths[0].repo_path, "t/f005.txt");
        assert_eq!(resp.pending_paths[0].reason, "Failed");
        assert_eq!(resp.pending_paths[1].reason, "SkippedAfterFailure");
        assert_eq!(resp.pending_paths.last().unwrap().repo_path, "u_dir_29");
    });
}

/// P2-R7-03：独占创建临时文件成功后，若首次 `metadata()` 查询返回普通 I/O 错误，
/// 平台创建函数内部必须自动清理空临时文件；无法清理时保留准确残留路径诊断。
#[test]
fn m12_r8_p2_03_exclusive_temp_create_metadata_failure_cleans_up_empty_file() {
    let dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p2-03-create-meta-fail");
    let pinned = platform::open_pinned_directory_nofollow(dir.path()).expect("pin dir");

    // 1. 首次 metadata 查询失败 -> 自动清理空临时文件，目录零残留
    let tmp_name_1 = ".turret-r8-p2-03-clean.tmp";
    let err1 = pinned
        .create_child_file_exclusive_nofollow_with_probe_for_test(tmp_name_1, |_| {
            Err(std::io::Error::other("injected post-create metadata error"))
        })
        .expect_err("injected metadata error must fail creation");
    assert!(
        err1.to_string().contains("injected post-create metadata error"),
        "got: {err1}"
    );
    assert!(
        !dir.path().join(tmp_name_1).exists(),
        "empty temp file MUST be cleaned up when post-create metadata query fails"
    );

    // 2. 在 POSIX 下在探针内锁死父目录权限阻止 unlink，验证错误信息如实报告残留空临时文件路径诊断
    if platform::current_platform() != PlatformTarget::Windows {
        let dir_path_for_probe = dir.path().to_path_buf();
        struct RestoreDirMode<'a>(&'a Path);
        impl Drop for RestoreDirMode<'_> {
            fn drop(&mut self) {
                let _ = platform::set_file_mode(self.0, 0o755);
            }
        }
        let _restore = RestoreDirMode(dir.path());
        let tmp_name_2 = ".turret-r8-p2-03-residual.tmp";
        let err2 = pinned
            .create_child_file_exclusive_nofollow_with_probe_for_test(tmp_name_2, |_| {
                platform::set_file_mode(&dir_path_for_probe, 0o555).expect("chmod dir 0555");
                Err(std::io::Error::other("injected metadata err with locked dir"))
            })
            .expect_err("must fail when metadata fails and cleanup is blocked");
        let _ = platform::set_file_mode(dir.path(), 0o755);
        assert!(
            err2.to_string().contains(tmp_name_2) && err2.to_string().contains("残留"),
            "when post-create cleanup fails, error MUST accurately report residual filename, got: {err2}"
        );
        // 清理测试产物
        let _ = fs::remove_file(dir.path().join(tmp_name_2));
    }
}

/// P2-R7-04：反向创建已删除文件在新建父目录后发生失败或取消时：
/// 1) 逆序清理本次新建的空祖先目录（`deep/sub` -> `deep`）；
/// 2) 绝不删除非本次新建的既有目录与文件；
/// 3) 若本次新建目录在清理前变为非空，绝不删除并如实报告残留目录路径。
#[test]
fn m12_r8_p2_04_hunk_discard_recreate_cleans_newly_created_ancestor_dirs_on_failure_and_keeps_nonempty(
) {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r8-p2-04-recreate-dir-cleanup", true);
        repo.write_file("deep/sub/file.txt", b"deep-content-1\ndeep-content-2\n");
        repo.write_file("existing/keep.txt", b"keep-me\n");
        repo.write_file("existing/new_sub/file.txt", b"nested-content\n");
        repo.write_file("nonempty/sub/file.txt", b"nonempty-content\n");
        repo.git_ok(&[
            "add",
            "deep/sub/file.txt",
            "existing/keep.txt",
            "existing/new_sub/file.txt",
            "nonempty/sub/file.txt",
        ]);
        repo.git_ok(&["commit", "-m", "feat: seed recreate ancestor cleanup fixture"]);

        fs::remove_dir_all(repo.path().join("deep")).expect("delete deep/");
        fs::remove_dir_all(repo.path().join("existing/new_sub")).expect("delete existing/new_sub/");
        fs::remove_dir_all(repo.path().join("nonempty")).expect("delete nonempty/");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r8-p2-04-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 恢复 deep/sub/file.txt 过程中发布写入失败 -> 本次新建的 deep/sub 和 deep 必须全部清理干净
        let diff_deep = read_unstaged_diff(&handle, &snap0, "deep/sub/file.txt", &repo.env_state).await;
        let err_deep = apply_hunk_with_publish_io_injector(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "deep/sub/file.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_deep.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p2-04-deep".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            Some(HunkDiscardPublishIoInjector {
                fail_after_bytes: 4,
                make_error: Box::new(|| {
                    std::io::Error::new(std::io::ErrorKind::StorageFull, "injected recreate ENOSPC")
                }),
            }),
        )
        .await
        .expect_err("recreate publish I/O error must fail");
        assert_eq!(err_deep.code, AppErrorCode::IoError);
        assert!(
            !repo.path().join("deep").exists(),
            "newly created empty ancestor dirs deep/sub and deep MUST be removed in reverse order"
        );

        // 2. 恢复 existing/new_sub/file.txt 失败 -> 仅清理本次新建的 existing/new_sub，既有 existing/ 与 keep.txt 完好无损
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let diff_ex =
            read_unstaged_diff(&handle, &snap1, "existing/new_sub/file.txt", &repo.env_state).await;
        let _err_ex = apply_hunk_with_publish_io_injector(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "existing/new_sub/file.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ex.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p2-04-existing".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            Some(HunkDiscardPublishIoInjector {
                fail_after_bytes: 0,
                make_error: Box::new(|| {
                    std::io::Error::new(std::io::ErrorKind::StorageFull, "injected existing ENOSPC")
                }),
            }),
        )
        .await
        .expect_err("recreate existing/new_sub/file.txt must fail");
        assert!(!repo.path().join("existing/new_sub").exists());
        assert_eq!(repo.read_file("existing/keep.txt"), b"keep-me\n");

        // 3. 新建的 nonempty/sub 在取消前变为非空 -> 绝不删除非空目录，并如实报告残留路径诊断
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let diff_ne =
            read_unstaged_diff(&handle, &snap2, "nonempty/sub/file.txt", &repo.env_state).await;
        let cancel_ne = CancellationToken::new();
        let cancel_ne_hook = cancel_ne.clone();
        let extra_file_path = repo.path().join("nonempty/sub/user_extra.txt");
        let err_ne = apply_hunk_with_after_temp_prepared_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "nonempty/sub/file.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ne.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r8-p2-04-nonempty".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            Some(&cancel_ne),
            Some(Box::new(move || {
                fs::write(&extra_file_path, b"user-created-file-must-survive\n")
                    .expect("plant user file inside newly created dir");
                cancel_ne_hook.cancel();
            })),
        )
        .await
        .expect_err("cancelled recreate must fail");
        assert_eq!(err_ne.code, AppErrorCode::Cancelled);
        assert_eq!(
            repo.read_file("nonempty/sub/user_extra.txt"),
            b"user-created-file-must-survive\n",
            "non-empty newly created directory MUST NEVER be deleted"
        );
        assert!(
            err_ne.message.contains("nonempty/sub") || err_ne.message.contains("残留"),
            "error must report uncleaned newly created dir path, got: {}",
            err_ne.message
        );
    });
}
