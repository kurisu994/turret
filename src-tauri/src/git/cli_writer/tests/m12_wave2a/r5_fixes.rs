//! Wave 2A 第 5 轮定点修复回归测试（覆盖全部 2 P0、11 P1、2 P2 剩余项）
//!
//! 严守 D0 测试隔离红线：独立临时根、隔离 Git 配置与隔离废纸篓目录，绝不触碰真实 AppData 或真实系统废纸篓，零新增平台 `#[cfg]` 分支。

use super::*;
use crate::git::cli_writer::discard_guard::reject_tracked_path_case_alias_or_physical_collision_for_target;
use crate::git::cli_writer::discard_index::{fold_path_case_key, DiscardAuthoritativeView};
use crate::git::cli_writer::gitignore::build_gitignore_rule_for_target;
use crate::git::cli_writer::write_support::build_readonly_aux_git_command_for_paths;
use crate::ipc::PrepareDiscardFilesRequest;
use crate::platform::{self, PlatformTarget};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 编译跨平台（零 `#[cfg]`）Git 阻塞包装器：当命中指定子命令时写入就绪哨兵文件并休眠等待取消，其余命令原样透传给真 Git（P1-R4-08）
pub(super) fn build_cross_platform_pausing_git_wrapper_bytes() -> &'static [u8] {
    static WRAPPER_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    WRAPPER_BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-r5-git-pause-build");
        let src_path = build_dir.path().join("git_pause_wrapper.rs");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let out_name = if is_windows { "git.exe" } else { "git" };
        let out_path = build_dir.path().join(out_name);
        let inner_imports = if is_windows {
            "use std::os::windows::process::CommandExt;\n"
        } else {
            ""
        };
        let inner_flag_snippet = if is_windows {
            "    const CREATE_NO_WINDOW: u32 = 0x0800_0000;\n    inner_cmd.creation_flags(CREATE_NO_WINDOW);\n"
        } else {
            ""
        };
        let wrapper_src = format!(
            r#"use std::env;
use std::fs;
{inner_imports}use std::process::{{Command, Stdio}};
use std::thread;
use std::time::Duration;

fn main() {{
    let exe = env::current_exe().expect("resolve wrapper exe");
    let cfg_path = exe.parent().expect("wrapper parent").join("git_pause.cfg");
    let cfg_raw = fs::read_to_string(&cfg_path).expect("read git_pause.cfg");
    let mut lines = cfg_raw.lines();
    let real_git = lines.next().expect("real_git").trim().to_string();
    let trigger_arg = lines.next().expect("trigger_arg").trim().to_string();
    let ready_file = lines.next().expect("ready_file").trim().to_string();

    let args_os: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let hit = !trigger_arg.is_empty()
        && args_os
            .iter()
            .any(|a| a.to_string_lossy() == trigger_arg.as_str());
    if hit && !fs::metadata(&ready_file).is_ok() {{
        let _ = fs::write(&ready_file, b"paused\n");
        thread::sleep(Duration::from_secs(30));
        std::process::exit(99);
    }}

    let mut inner_cmd = Command::new(&real_git);
    inner_cmd
        .args(&args_os)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
{inner_flag_snippet}    let status = inner_cmd.status().expect("spawn real git");
    std::process::exit(status.code().unwrap_or(1));
}}
"#
        );
        fs::write(&src_path, wrapper_src).expect("write git_pause_wrapper.rs");

        let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
            if is_windows {
                OsString::from("rustc.exe")
            } else {
                OsString::from("rustc")
            }
        });
        let template_spec = platform::build_git_command_spec(
            platform::current_platform(),
            None,
            &[],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let compile_spec = platform::OsCommandSpec {
            program: rustc_bin,
            args: vec![
                OsString::from("--edition=2021"),
                src_path.as_os_str().to_os_string(),
                OsString::from("-o"),
                out_path.as_os_str().to_os_string(),
            ],
            cwd: Some(build_dir.path().to_path_buf()),
            policy: template_spec.policy,
        };
        let out = platform::build_std_command_os(&compile_spec)
            .output()
            .expect("compile pausing git wrapper via rustc");
        assert!(
            out.status.success(),
            "rustc failed compiling pausing git wrapper:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        fs::read(&out_path).expect("read compiled pausing git wrapper")
    })
}

/// 递归严格采集目录内所有文件的相对路径与原始字节，严禁吞掉遍历或读取错误（P1-R4-09 / P2-R5-01）
fn snapshot_dir_tree_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let entries = fs::read_dir(dir)
            .unwrap_or_else(|err| panic!("snapshot_dir_tree_bytes read_dir '{}' failed: {err}", dir.display()));
        for entry_res in entries {
            let entry = entry_res.unwrap_or_else(|err| {
                panic!("snapshot_dir_tree_bytes entry in '{}' failed: {err}", dir.display())
            });
            let p = entry.path();
            let meta = fs::symlink_metadata(&p).unwrap_or_else(|err| {
                panic!("snapshot_dir_tree_bytes metadata '{}' failed: {err}", p.display())
            });
            if meta.file_type().is_dir() {
                walk(base, &p, out);
            } else if meta.file_type().is_file() {
                let rel = p
                    .strip_prefix(base)
                    .expect("strip snapshot base prefix")
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = fs::read(&p).unwrap_or_else(|err| {
                    panic!("snapshot_dir_tree_bytes read '{}' failed: {err}", p.display())
                });
                out.insert(rel, bytes);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// P0-R4-01：已跟踪文件配置自定义 clean/smudge 过滤器时，单块 Discard 必须拒绝且工作区完整原始字节（含 LOCAL: 行与未选块）保持不变；
/// 同时验证无过滤器的普通双 Hunk 对照与往返无损 EOL 配置仍正常成功且未选块保持不变。
#[test]
fn m12_r5_p0_01_tracked_hunk_discard_rejects_custom_filter_and_allows_plain_control() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 真实自定义 clean/smudge 过滤器场景（clean 剥离 LOCAL: 行，smudge = cat）
        let repo = TempGitRepo::new("turret-m12-r5-p0-01-filter", true);
        repo.git_ok(&[
            "config",
            "--local",
            "filter.striplocal.clean",
            "sed '/^LOCAL:/d'",
        ]);
        repo.git_ok(&["config", "--local", "filter.striplocal.smudge", "cat"]);
        repo.write_file(".gitattributes", b"a.txt filter=striplocal\n");

        let mut base = String::new();
        for i in 1..=20 {
            base.push_str(&format!("line-{i:02}\n"));
        }
        repo.write_file("a.txt", base.as_bytes());
        repo.git_ok(&["add", ".gitattributes", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add filtered file"]);

        // 修改第 2 行（Hunk 0）与第 18 行（Hunk 1），并在 Hunk 1 附近加入不在 Index 中的本地备注
        let mut modified = String::new();
        for i in 1..=20 {
            match i {
                2 => modified.push_str("line-02-hunk0-edited\n"),
                17 => {
                    modified.push_str("line-17\n");
                    modified.push_str("LOCAL:本地重要备注绝不能被过滤器删除\n");
                }
                18 => modified.push_str("line-18-hunk1-edited\n"),
                _ => modified.push_str(&format!("line-{i:02}\n")),
            }
        }
        repo.write_file("a.txt", modified.as_bytes());

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p0-01-filter-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open filtered repo");

        let diff = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: Some("req-r5-p0-01-filter".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff of filtered file");
        assert_eq!(diff.hunk_count, 2, "must produce two distant hunks");

        let err = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r5-p0-01-filter-discard".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("custom clean/smudge filter tracked hunk discard MUST be rejected");
        assert_eq!(err.code, AppErrorCode::InvalidInput, "got: {}", err.message);
        assert!(
            err.message.contains("filter=striplocal") || err.message.contains("过滤器"),
            "error should explain filter rejection, got: {}",
            err.message
        );
        // 关键安全断言：工作区完整原始字节（含 LOCAL: 行与第 2 个 Hunk）毫发无损
        assert_eq!(
            repo.read_file("a.txt"),
            modified.as_bytes(),
            "worktree bytes including LOCAL: line and hunk 1 must remain byte-identical"
        );

        // 2. 混合行尾 + text=auto eol=lf 往返有损场景：也必须拒绝，防止未选块中的 CRLF 被悄悄改写
        let lossy_repo = TempGitRepo::new("turret-m12-r5-p0-01-eol-lossy", true);
        lossy_repo.write_file(".gitattributes", b"mixed.txt text eol=lf\n");
        let mut mixed_base = Vec::new();
        for i in 1..=20 {
            mixed_base.extend_from_slice(format!("line-{i:02}\n").as_bytes());
        }
        lossy_repo.write_file("mixed.txt", &mixed_base);
        lossy_repo.git_ok(&["add", ".gitattributes", "mixed.txt"]);
        lossy_repo.git_ok(&["commit", "-m", "feat: seed mixed eol"]);

        // 第 2 行修改为 LF，第 18 行含 CRLF 字节（往返 eol=lf 会把第 18 行 CRLF 静默变成 LF）
        let mut mixed_mod = Vec::new();
        for i in 1..=20 {
            match i {
                2 => mixed_mod.extend_from_slice(b"line-02-edited\n"),
                18 => mixed_mod.extend_from_slice(b"line-18-keep-crlf\r\n"),
                _ => mixed_mod.extend_from_slice(format!("line-{i:02}\n").as_bytes()),
            }
        }
        lossy_repo.write_file("mixed.txt", &mixed_mod);

        let lossy_data = ExclusiveTempDir::new_or_panic("turret-m12-r5-p0-01-lossy-data");
        let lossy_mgr = lossy_repo.new_isolated_manager(lossy_data.path());
        let (lossy_handle, lossy_snap) = lossy_mgr
            .open_repo_handle(lossy_repo.path(), None)
            .await
            .expect("open lossy repo");
        let lossy_diff = reader::read_file_diff_with_env(
            &lossy_handle,
            DiffRequest {
                repo_id: lossy_snap.repo_id.clone(),
                repo_path: "mixed.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: lossy_snap.state_version,
                index_version: lossy_snap.index_version,
                request_id: Some("req-r5-p0-01-lossy".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &lossy_repo.env_state,
        )
        .await
        .expect("read lossy diff");
        let lossy_err = apply_hunk(
            &lossy_handle,
            ApplyHunkRequest {
                repo_id: lossy_snap.repo_id.clone(),
                repo_path: "mixed.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: lossy_diff.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r5-p0-01-lossy".to_string(),
                expected_state_version: lossy_snap.state_version,
                expected_index_version: lossy_snap.index_version,
            },
            None,
        )
        .await
        .expect_err("lossy EOL roundtrip tracked hunk discard MUST be rejected");
        assert_eq!(lossy_err.code, AppErrorCode::InvalidInput);
        assert_eq!(lossy_repo.read_file("mixed.txt"), mixed_mod);

        // 3. 无过滤器的普通双 Hunk 对照：只 Discard 第 1 个块，成功且未选块与普通备注保持不变
        let plain_repo = TempGitRepo::new("turret-m12-r5-p0-01-plain", true);
        plain_repo.write_file("a.txt", base.as_bytes());
        plain_repo.git_ok(&["add", "a.txt"]);
        plain_repo.git_ok(&["commit", "-m", "feat: add plain file"]);
        plain_repo.write_file("a.txt", modified.as_bytes());

        let plain_data = ExclusiveTempDir::new_or_panic("turret-m12-r5-p0-01-plain-data");
        let plain_mgr = plain_repo.new_isolated_manager(plain_data.path());
        let (plain_handle, plain_snap) = plain_mgr
            .open_repo_handle(plain_repo.path(), None)
            .await
            .expect("open plain repo");
        let plain_diff = reader::read_file_diff_with_env(
            &plain_handle,
            DiffRequest {
                repo_id: plain_snap.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: plain_snap.state_version,
                index_version: plain_snap.index_version,
                request_id: Some("req-r5-p0-01-plain".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &plain_repo.env_state,
        )
        .await
        .expect("read plain diff");
        assert_eq!(plain_diff.hunk_count, 2);

        apply_hunk(
            &plain_handle,
            ApplyHunkRequest {
                repo_id: plain_snap.repo_id.clone(),
                repo_path: "a.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: plain_diff.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r5-p0-01-plain-discard".to_string(),
                expected_state_version: plain_snap.state_version,
                expected_index_version: plain_snap.index_version,
            },
            None,
        )
        .await
        .expect("plain file without filter must succeed single hunk discard");

        let mut expected_plain = String::new();
        for i in 1..=20 {
            match i {
                17 => {
                    expected_plain.push_str("line-17\n");
                    expected_plain.push_str("LOCAL:本地重要备注绝不能被过滤器删除\n");
                }
                18 => expected_plain.push_str("line-18-hunk1-edited\n"),
                _ => expected_plain.push_str(&format!("line-{i:02}\n")),
            }
        }
        assert_eq!(
            plain_repo.read_file("a.txt"),
            expected_plain.as_bytes(),
            "plain control must only revert hunk 0 and preserve unselected hunk 1 & note"
        );
    });
}

/// P0-R4-02：更新已有 `.gitignore` 时必须完整保留原文件的用户扩展属性与 macOS 资源分支（`com.apple.ResourceFork`）
#[test]
fn m12_r5_p0_02_gitignore_update_preserves_xattrs_and_resource_fork() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p0-02-xattr", true);
        repo.write_file(".gitignore", b"*.bak\n");
        repo.write_file("build.log", b"log output\n");

        let gi_path = repo.path().join(".gitignore");
        let cur_plat = platform::current_platform();
        let mut expected_xattrs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        if cur_plat == PlatformTarget::MacOs {
            expected_xattrs.push((
                b"com.turret.user.note".to_vec(),
                b"preserve-macos-xattr-payload".to_vec(),
            ));
            expected_xattrs.push((
                b"com.apple.ResourceFork".to_vec(),
                b"TURRET-RSRC-FORK-DATA-0123456789".to_vec(),
            ));
        } else if cur_plat == PlatformTarget::Linux {
            expected_xattrs.push((
                b"user.turret.note".to_vec(),
                b"preserve-linux-xattr-payload".to_vec(),
            ));
        }

        let mut xattrs_seeded = false;
        if !expected_xattrs.is_empty() {
            let f = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&gi_path)
                .expect("open .gitignore for seeding xattrs");
            match platform::apply_and_verify_file_xattrs(&f, &expected_xattrs) {
                Ok(()) => {
                    xattrs_seeded = true;
                }
                Err(err) if err.kind() == ErrorKind::Unsupported => {
                    eprintln!("[M12-ENV-UNSUPPORTED] 当前临时文件系统不支持扩展属性: {err}");
                }
                Err(err) => panic!("seed xattrs on .gitignore failed: {err}"),
            }
        }
        if cur_plat == PlatformTarget::MacOs {
            assert!(
                xattrs_seeded,
                "macOS APFS/HFS+ temp dir must support xattrs and com.apple.ResourceFork"
            );
            // 同步通过 macOS 命名分支 `..namedfork/rsrc` 确认资源分支已真实写入
            let rsrc_bytes =
                fs::read(gi_path.join("..namedfork/rsrc")).expect("read initial resource fork");
            assert_eq!(rsrc_bytes, b"TURRET-RSRC-FORK-DATA-0123456789");
        }

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p0-02-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let resp = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "build.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/build.log".to_string(),
                operation_id: "op-r5-p0-02-gi".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("append_gitignore with xattrs/resource fork must succeed");
        assert!(!resp.already_present);
        assert_eq!(repo.read_file(".gitignore"), b"*.bak\n/build.log\n");

        if xattrs_seeded {
            let after_file = fs::File::open(&gi_path).expect("reopen updated .gitignore");
            let after_xattrs =
                platform::read_file_xattrs(&after_file).expect("read xattrs after update");
            for (k, v) in &expected_xattrs {
                assert!(
                    after_xattrs.iter().any(|(ak, av)| ak == k && av == v),
                    "expected xattr '{}' to be preserved after .gitignore replace, actual: {after_xattrs:?}",
                    String::from_utf8_lossy(k)
                );
            }
            if cur_plat == PlatformTarget::MacOs {
                let rsrc_after = fs::read(gi_path.join("..namedfork/rsrc"))
                    .expect("read resource fork after update");
                assert_eq!(
                    rsrc_after, b"TURRET-RSRC-FORK-DATA-0123456789",
                    "macOS ResourceFork must survive .gitignore atomic swap"
                );
            }
        }
    });
}

/// P1-R4-01：删除整个目录后批量恢复共享同一缺失父目录的多个已跟踪文件必须全部成功；
/// 但若在批次中途父目录被外部替换为其他目录或符号链接，后续项仍必须 fail-closed 拒绝。
#[test]
fn m12_r5_p1_01_batch_restore_shared_missing_parent_dir_succeeds_and_rejects_external_swap() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 正常场景：删除整个 dir（含嵌套子目录），同批 Discard 3 个已删除文件全部成功
        let repo = TempGitRepo::new("turret-m12-r5-p1-01-ok", true);
        repo.write_file("dir/a.txt", b"alpha-body\n");
        repo.write_file("dir/b.txt", b"beta-body\n");
        repo.write_file("dir/nested/c.txt", b"gamma-body\n");
        repo.git_ok(&["add", "dir"]);
        repo.git_ok(&["commit", "-m", "feat: add shared dir files"]);

        fs::remove_dir_all(repo.path().join("dir")).expect("delete whole dir");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-01-ok-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![
                    "dir/a.txt".to_string(),
                    "dir/b.txt".to_string(),
                    "dir/nested/c.txt".to_string(),
                ],
            },
        )
        .await
        .expect("prepare batch restore with shared missing parent");
        assert_eq!(prepared.expected_targets.len(), 3);

        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared.repo_id,
                paths: vec![
                    "dir/a.txt".to_string(),
                    "dir/b.txt".to_string(),
                    "dir/nested/c.txt".to_string(),
                ],
                expected_targets: prepared.expected_targets,
                operation_id: "op-r5-p1-01-batch-ok".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect("batch restore sharing missing parent dir must succeed");
        assert!(!resp.partial_failure, "resp={resp:?}");
        assert!(resp.pending_paths.is_empty());
        assert_eq!(resp.results.len(), 3);
        assert_eq!(repo.read_file("dir/a.txt"), b"alpha-body\n");
        assert_eq!(repo.read_file("dir/b.txt"), b"beta-body\n");
        assert_eq!(repo.read_file("dir/nested/c.txt"), b"gamma-body\n");

        // 2. 防护场景：第 1 项重建 dir 后，第 2 项启动前 dir 被外部替换为仓外符号链接（或全新目录），第 2 项必须拒绝
        let repo2 = TempGitRepo::new("turret-m12-r5-p1-01-swap", true);
        let outside = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-01-outside");
        repo2.write_file("dir/a.txt", b"alpha-2\n");
        repo2.write_file("dir/b.txt", b"beta-2\n");
        repo2.git_ok(&["add", "dir"]);
        repo2.git_ok(&["commit", "-m", "feat: add shared dir for swap"]);
        fs::remove_dir_all(repo2.path().join("dir")).expect("remove dir");

        let data2 = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-01-swap-data");
        let trash2 = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-01-swap-trash");
        let mgr2 = repo2.new_isolated_manager(data2.path());
        let (handle2, snap2) = mgr2
            .open_repo_handle(repo2.path(), None)
            .await
            .expect("open repo2");
        let prep2 = prepare_discard_files(
            &handle2,
            PrepareDiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["dir/a.txt".to_string(), "dir/b.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare repo2");

        let repo2_dir = repo2.path().join("dir");
        let outside_dir = outside.path().to_path_buf();
        let swapped = Arc::new(AtomicBool::new(false));
        let swapped_c = Arc::clone(&swapped);

        let resp2 = discard_files_with_hooks(
            &handle2,
            DiscardFilesRequest {
                repo_id: prep2.repo_id,
                paths: vec!["dir/a.txt".to_string(), "dir/b.txt".to_string()],
                expected_targets: prep2.expected_targets,
                operation_id: "op-r5-p1-01-swap".to_string(),
                expected_state_version: prep2.state_version,
                expected_index_version: prep2.index_version,
            },
            TrashTarget::IsolatedDir(trash2.path().to_path_buf()),
            None,
            DiscardTestHooks {
                before_restore_item: Some(Box::new(move |idx| {
                    if idx == 1 {
                        // 第 1 项已完成重建 dir，在执行第 2 项前由外部替换为另一个目录或符号链接
                        fs::remove_dir_all(&repo2_dir).expect("remove rebuilt dir");
                        if !try_create_test_dir_symlink(&outside_dir, &repo2_dir, "dir->outside") {
                            // 若受限于权限无法建符号链接，退而替换为全新物理目录（不同 inode/identity）同样必须被拦截
                            fs::create_dir(&repo2_dir).expect("create foreign dir");
                        }
                        swapped_c.store(true, Ordering::SeqCst);
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("partial failure returns structured response");
        assert!(swapped.load(Ordering::SeqCst));
        assert!(
            resp2.partial_failure,
            "external swap of batch-created parent dir MUST reject item 2"
        );
        assert_eq!(resp2.results.len(), 1);
        assert_eq!(resp2.pending_paths.len(), 1);
        assert_eq!(resp2.pending_paths[0].repo_path, "dir/b.txt");
        assert!(
            !outside.path().join("b.txt").exists(),
            "outside dir must never be written"
        );
    });
}

/// P1-R4-02：变更文件超过扫描指纹缓存上限后，排序靠后的文本文件经正式 Diff 读取按需登记指纹后，Stage Hunk 与 Discard Hunk 均必须成功；
/// 且未读 Diff（无有效指纹依据）或读 Diff 后被外部篡改仍必须 fail-closed 拒绝。
#[test]
fn m12_r5_p1_02_hunk_write_beyond_scan_worktree_cap_succeeds_via_diff_verified_fp() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p1-02-cap", true);
        let _cap_guard = reader::ScopedScanWorktreeCapGuard::for_repo(repo.path(), 2);
        let names = ["f01.txt", "f02.txt", "f03.txt", "f04.txt", "f05_tail.txt"];
        let (base_bytes, mod_bytes) = make_two_hunk_file_pair(b"\n", false);
        for name in names {
            repo.write_file(name, &base_bytes);
        }
        repo.git_ok(&["add", "."]);
        repo.git_ok(&["commit", "-m", "feat: add 5 tracked files"]);
        for name in names {
            repo.write_file(name, &mod_bytes);
        }

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-02-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo with lowered scan cap");

        // 确认排序靠后的 f05_tail.txt 确实落在扫描指纹上限（2 项）之外
        let (_, _, published) = handle.latest_published_worktree_targets();
        assert!(
            published.len() <= 2 && !published.contains_key("f05_tail.txt"),
            "f05_tail.txt must be outside published scan worktree cap, published={:?}",
            published.keys().collect::<Vec<_>>()
        );

        // 1. 正式 Diff 读取按需验证并登记 f05_tail.txt 的目标指纹
        let diff0 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "f05_tail.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: Some("req-r5-p1-02-diff0".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff for tail file beyond cap");
        assert_eq!(diff0.hunk_count, 2);

        // 2. Stage Hunk 1 必须成功
        let snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "f05_tail.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 1,
                hunk_id: Some("hunk-1".to_string()),
                source_fingerprint: diff0.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r5-p1-02-stage-h1".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("stage hunk beyond 16,384 scan cap must succeed");
        assert_ne!(read_index_blob_bytes(&repo, "f05_tail.txt"), base_bytes);

        // 3. 重新读取 Diff 并 Discard Hunk 0 必须成功
        let diff1 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "f05_tail.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: Some("req-r5-p1-02-diff1".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff after stage");
        assert_eq!(diff1.hunk_count, 1);

        let snap2 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "f05_tail.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff1.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r5-p1-02-discard-h0".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("discard hunk beyond 16,384 scan cap must succeed");
        assert_eq!(
            repo.read_file("f05_tail.txt"),
            read_index_blob_bytes(&repo, "f05_tail.txt"),
            "after discarding remaining unstaged hunk, worktree must match index"
        );

        // 4. P2-R5-01 反例：先读取 f04.txt 的真实 Diff 获取合法 source_fingerprint，再仅清除按需工作区指纹表（保留来源锚点表），
        //    精确证明“缺失按需工作区确认指纹”分支会 fail-closed 拒绝，绝非因全零指纹提前触发指纹不匹配！
        let diff_f04 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "f04.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap2.state_version,
                index_version: snap2.index_version,
                request_id: Some("req-r5-p1-02-f04-real".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read real diff for f04.txt");
        reader::clear_diff_verified_worktree_targets_only_for_repo_for_test(&snap2.repo_id);

        let missing_err = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "f04.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_f04.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r5-p1-02-missing-anchor".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect_err("tail file with missing diff-verified worktree fp MUST be rejected");
        assert_eq!(missing_err.code, AppErrorCode::StaleState);
        assert!(
            missing_err.message.contains("工作区确认指纹"),
            "must fail specifically on missing worktree confirmation fingerprint, got: {}",
            missing_err.message
        );
    });
}

/// P1-R4-03：按需 Discard 确认表达到上限后通过 LRU 淘汰旧记录，新目标可继续预览并成功 Discard；
/// 被淘汰的旧确认依据提交时仍必须被 fail-closed 拒绝，重新预览后再提交则成功。
#[test]
fn m12_r5_p1_03_prepared_discard_table_lru_evicts_and_rejects_evicted_confirmation() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p1-03-lru", true);
        repo.write_file("u1.txt", b"u1-body\n");
        repo.write_file("u2.txt", b"u2-body\n");
        repo.write_file("u3.txt", b"u3-body\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-03-data");
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-03-trash");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 清空发布表模拟超 16,384 场景，并将按需准备表上限降为 2
        handle.clear_published_worktree_targets_for_test();
        handle.set_prepared_worktree_target_cap_for_test(Some(2));

        let _prep1 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u1.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare u1");
        let _prep2 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u2.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare u2");

        // 第 3 次预览超过上限 2：必须按 LRU 淘汰 u1.txt 并成功建立 u3.txt 确认记录（绝不卡死在无法恢复的上限错误）
        let prep3 = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u3.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare u3 must succeed via LRU eviction instead of deadlocking on cap");

        // 1. 新登记的 u3.txt 立即执行 Discard 必须成功（验证 LRU 淘汰后新预览立即可用）
        let resp3 = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: prep3.repo_id,
                paths: vec!["u3.txt".to_string()],
                expected_targets: prep3.expected_targets,
                operation_id: "op-r5-p1-03-u3".to_string(),
                expected_state_version: prep3.state_version,
                expected_index_version: prep3.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("discard u3 must succeed");
        assert!(!resp3.partial_failure);
        assert!(!repo.path().join("u3.txt").exists());

        // 2. 在新版本上再次填满上限 2 淘汰 u1.txt，验证被淘汰的旧确认依据提交时被 fail-closed 拒绝（而非因版本号过期误通过）
        repo.write_file("u4.txt", b"u4-body\n");
        let snap1 = manager
            .get_snapshot(&snap0.repo_id, None)
            .await
            .expect("refresh snap1");
        handle.clear_published_worktree_targets_for_test();
        handle.set_prepared_worktree_target_cap_for_test(Some(2));

        let prep1_b = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["u1.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare u1_b");
        let _prep2_b = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["u2.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare u2_b");
        let _prep4_b = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["u4.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare u4_b evicting u1_b");

        let evicted_err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: prep1_b.repo_id.clone(),
                paths: vec!["u1.txt".to_string()],
                expected_targets: prep1_b.expected_targets.clone(),
                operation_id: "op-r5-p1-03-evicted-u1".to_string(),
                expected_state_version: prep1_b.state_version,
                expected_index_version: prep1_b.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("evicted confirmation must be rejected fail-closed");
        assert_eq!(evicted_err.code, AppErrorCode::StaleState);
        assert!(
            !evicted_err.message.contains("Stale state_version"),
            "evicted confirmation must be rejected by missing prepared baseline, not version mismatch: {}",
            evicted_err.message
        );
        assert_eq!(repo.read_file("u1.txt"), b"u1-body\n");

        // 3. 重新预览 u1.txt 后再次 Discard 必须成功
        let prep1_retry = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["u1.txt".to_string()],
            },
            None,
        )
        .await
        .expect("re-prepare u1");
        let resp1 = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: prep1_retry.repo_id,
                paths: vec!["u1.txt".to_string()],
                expected_targets: prep1_retry.expected_targets,
                operation_id: "op-r5-p1-03-u1-retry".to_string(),
                expected_state_version: prep1_retry.state_version,
                expected_index_version: prep1_retry.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("re-prepared u1 discard must succeed");
        assert!(!resp1.partial_failure);
        assert!(!repo.path().join("u1.txt").exists());
    });
}

/// P1-R4-04：`core.excludesFile` + `include.path` 指向工作区内未跟踪配置文件 `override.cfg` 时，
/// 同批先回收 `override.cfg` 后原忽略规则恢复生效，`foo.txt` 已变为被忽略文件，不得被回收且须保留在工作区并写入 `pending_paths`。
#[test]
fn m12_r5_p1_04_discard_refreshes_ignore_visibility_after_include_path_override_trashed() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p1-04-include", true);
        let aux_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-04-aux");
        let base_excludes = aux_dir.path().join("base.excludes");
        let empty_excludes = aux_dir.path().join("empty.excludes");
        fs::write(&base_excludes, b"foo.txt\n").expect("write base excludes");
        fs::write(&empty_excludes, b"").expect("write empty excludes");

        let base_excl_str = base_excludes.to_string_lossy().replace('\\', "/");
        let empty_excl_str = empty_excludes.to_string_lossy().replace('\\', "/");

        // 工作区内未跟踪的 override.cfg 覆盖 core.excludesFile 为空文件，使 foo.txt 初始可见
        repo.write_file(
            "override.cfg",
            format!("[core]\n\texcludesFile = {empty_excl_str}\n").as_bytes(),
        );
        repo.write_file("foo.txt", b"must-survive-once-ignored\n");

        repo.git_ok(&["config", "--local", "core.excludesFile", &base_excl_str]);
        // .git/config 中的相对 include.path 相对于 .git/ 解析，因此 ../override.cfg 指向工作区根的 override.cfg
        repo.git_ok(&["config", "--local", "include.path", "../override.cfg"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-04-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["override.cfg".to_string(), "foo.txt".to_string()],
            },
        )
        .await
        .expect("both override.cfg and foo.txt are initially visible");
        assert_eq!(prepared.expected_targets.len(), 2);

        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared.repo_id,
                paths: vec!["override.cfg".to_string(), "foo.txt".to_string()],
                expected_targets: prepared.expected_targets,
                operation_id: "op-r5-p1-04-include".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect("partial failure returns structured response");

        assert!(resp.partial_failure, "foo.txt becoming ignored must stop and report pending");
        assert!(!repo.path().join("override.cfg").exists(), "override.cfg trashed");
        assert_eq!(
            repo.read_file("foo.txt"),
            b"must-survive-once-ignored\n",
            "newly ignored foo.txt MUST NOT be trashed"
        );
        assert_eq!(resp.pending_paths.len(), 1);
        assert_eq!(resp.pending_paths[0].repo_path, "foo.txt");
    });
}

/// P1-R4-05：物理身份保护必须覆盖（1）未跟踪目录内包含指向已跟踪文件的硬链接成员，（2）超过 16,384 个已跟踪文件时跨不同父目录的硬链接别名。
#[test]
fn m12_r5_p1_05_physical_identity_protects_dir_member_hardlink_and_over_16384_tracked_files() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 目录成员硬链接碰撞：预览与执行两侧均必须拒绝且保留目录与已跟踪文件
        let repo = TempGitRepo::new("turret-m12-r5-p1-05-dir-hl", true);
        repo.write_file("tracked.txt", b"precious-tracked-bytes\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add tracked for hardlink"]);

        repo.write_file("u/normal.txt", b"ordinary\n");
        fs::hard_link(
            repo.path().join("tracked.txt"),
            repo.path().join("u/alias.txt"),
        )
        .expect("create hardlink inside untracked dir");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-05-data");
        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-05-trash");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let prep_err = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u".to_string()],
            },
            None,
        )
        .await
        .expect_err("prepare_discard_files must reject untracked dir containing hardlink to tracked file");
        assert_eq!(prep_err.code, AppErrorCode::InvalidInput);
        assert!(
            prep_err.message.contains("物理文件节点")
                || prep_err.message.contains("物理节点")
                || prep_err.message.contains("硬链接"),
            "got: {}",
            prep_err.message
        );

        let direct_expected = probe_expected_targets(handle.worktree_root(), &["u"]);
        let disc_err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u".to_string()],
                expected_targets: direct_expected,
                operation_id: "op-r5-p1-05-dir-hl".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("discard_files must also reject untracked dir containing hardlink to tracked file");
        assert_eq!(disc_err.code, AppErrorCode::InvalidInput);
        assert!(repo.path().join("u/alias.txt").exists());
        assert_eq!(repo.read_file("tracked.txt"), b"precious-tracked-bytes\n");

        // 2. 超过 16,384 个已跟踪条目时，跨不同父目录且折叠键不同的硬链接别名仍必须被拦截
        let repo_big = TempGitRepo::new("turret-m12-r5-p1-05-over16k", true);
        repo_big.write_file("deep/sub/real_tracked.txt", b"big-repo-tracked\n");
        repo_big.write_file("other_parent/placeholder.txt", b"x\n");
        let alias_path = repo_big.path().join("other_parent/cross_dir_hl.txt");
        fs::hard_link(
            repo_big.path().join("deep/sub/real_tracked.txt"),
            &alias_path,
        )
        .expect("create cross-dir hardlink");
        let alias_id = platform::symlink_file_identity(&alias_path).expect("alias id");

        let mut view = DiscardAuthoritativeView::default();
        for i in 0..17_000usize {
            let p = format!("bulk/d{}/f{i:05}.txt", i / 500).into_bytes();
            let folded = fold_path_case_key(&p);
            view.stage0_entries
                .insert(p.clone(), (0o100644, "0".repeat(40)));
            view.folded_stage0.insert(folded, p);
        }
        let real_raw = b"deep/sub/real_tracked.txt".to_vec();
        view.stage0_entries
            .insert(real_raw.clone(), (0o100644, "1".repeat(40)));
        view.folded_stage0
            .insert(fold_path_case_key(&real_raw), real_raw);

        let big_err = reject_tracked_path_case_alias_or_physical_collision_for_target(
            repo_big.path(),
            b"other_parent/cross_dir_hl.txt",
            false,
            Some(alias_id),
            &[],
            &[],
            &view,
            true,
            platform::current_platform(),
            "other_parent/cross_dir_hl.txt",
            "Discard",
        )
        .expect_err("physical collision check MUST NOT skip candidates when tracked files > 16,384");
        assert_eq!(big_err.code, AppErrorCode::InvalidInput);
        assert!(
            big_err.message.contains("deep/sub/real_tracked.txt"),
            "error should cite collided tracked path, got: {}",
            big_err.message
        );
    });
}

/// P1-R4-06：POSIX 上合法含字面反斜杠 `\` 的文件名从正式预览到实际 Discard 往返成功；
/// 同时验证 Windows 与 POSIX 生成 `.gitignore` 规则时对反斜杠与特殊字符的差异化处理。
#[test]
fn m12_r5_p1_06_posix_literal_backslash_discard_roundtrip_and_windows_gitignore_rules() {
    // 1. 纯逻辑跨平台验证 Windows 与 POSIX 的 `.gitignore` 规则生成
    assert_eq!(
        build_gitignore_rule_for_target(
            r"logs\app.log",
            IgnoreRuleMode::ExactPath,
            false,
            PlatformTarget::Windows
        )
        .expect("win exact"),
        "/logs/app.log"
    );
    assert_eq!(
        build_gitignore_rule_for_target(
            r"logs\app.log",
            IgnoreRuleMode::Directory,
            false,
            PlatformTarget::Windows
        )
        .expect("win dir"),
        "/logs/"
    );
    assert_eq!(
        build_gitignore_rule_for_target(
            r"logs\app.log",
            IgnoreRuleMode::Extension,
            false,
            PlatformTarget::Windows
        )
        .expect("win ext"),
        "*.log"
    );
    assert_eq!(
        build_gitignore_rule_for_target(
            r"dir\a [1]\b*.txt",
            IgnoreRuleMode::ExactPath,
            false,
            PlatformTarget::Windows
        )
        .expect("win escape"),
        r"/dir/a \[1\]/b\*.txt"
    );
    assert_eq!(
        build_gitignore_rule_for_target(
            r"Src\Tracked.txt",
            IgnoreRuleMode::ExactPath,
            false,
            PlatformTarget::MacOs
        )
        .expect("posix literal backslash"),
        r"/Src\\Tracked.txt"
    );

    // 2. POSIX 真实文件系统往返：含字面 `\` 的单文件名可完成 repo_prepare_discard_files -> repo_discard_files
    if platform::current_platform() == PlatformTarget::Windows {
        return;
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p1-06-bs", true);
        let tracked_bs = r"Keep\Backslash.txt";
        let untracked_bs = r"Src\Tracked.txt";

        repo.write_file(tracked_bs, b"tracked-backslash-base\n");
        repo.git_ok(&["add", tracked_bs]);
        repo.git_ok(&["commit", "-m", "feat: add literal backslash file"]);

        repo.write_file(tracked_bs, b"tracked-backslash-edited\n");
        repo.write_file(untracked_bs, b"untracked-backslash-body\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-06-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![tracked_bs.to_string(), untracked_bs.to_string()],
            },
        )
        .await
        .expect("POSIX literal backslash files must succeed prepare_discard_files");
        assert_eq!(prepared.expected_targets.len(), 2);

        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared.repo_id,
                paths: vec![tracked_bs.to_string(), untracked_bs.to_string()],
                expected_targets: prepared.expected_targets,
                operation_id: "op-r5-p1-06-bs".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect("POSIX literal backslash files must succeed repo_discard_files");
        assert!(!resp.partial_failure, "resp={resp:?}");
        assert_eq!(repo.read_file(tracked_bs), b"tracked-backslash-base\n");
        assert!(!repo.path().join(untracked_bs).exists());
    });
}

/// P1-R4-08：未跟踪 Hunk 的只读辅助 Git 命令（`check-attr` / `hash-object`）在真实执行中途被取消时，
/// 必须返回 `AppErrorCode::Cancelled`，绝不误报为 `GitCliFailed`、`InvalidInput` 或 `StaleState`。
#[test]
fn m12_r5_p1_08_untracked_hunk_aux_git_command_mid_execution_cancel_returns_cancelled() {
    let rt = build_test_rt();
    rt.block_on(async {
        for trigger_cmd in ["check-attr", "hash-object"] {
            let repo = TempGitRepo::new(&format!("turret-m12-r5-p1-08-{trigger_cmd}"), true);
            let mut ut_body = String::new();
            for i in 1..=10 {
                ut_body.push_str(&format!("ut-line-{i:02}\n"));
            }
            repo.write_file("brand_new.txt", ut_body.as_bytes());

            // 挂载跨平台 Git 阻塞包装器
            let wrapper_dir =
                ExclusiveTempDir::new_or_panic(&format!("turret-r5-p1-08-wrap-{trigger_cmd}"));
            let is_windows = platform::current_platform() == PlatformTarget::Windows;
            let wrapper_bin = wrapper_dir
                .path()
                .join(if is_windows { "git.exe" } else { "git" });
            fs::write(&wrapper_bin, build_cross_platform_pausing_git_wrapper_bytes())
                .expect("write pausing wrapper bin");
            platform::set_executable_permissions(&wrapper_bin).expect("chmod wrapper");

            let real_git = repo.env_state.resolve_git_program(None);
            let ready_file = wrapper_dir.path().join("paused.ready");
            // 先不触发暂停，等 open_repo 与 read_file_diff 完成后再开启触发
            let cfg_path = wrapper_dir.path().join("git_pause.cfg");
            fs::write(
                &cfg_path,
                format!("{real_git}\n\n{}\n", ready_file.display()),
            )
            .expect("write initial pass-through cfg");

            let env_state = EnvFixState::with_prepended_path_for_test(wrapper_dir.path().to_path_buf());
            let data_dir =
                ExclusiveTempDir::new_or_panic(&format!("turret-r5-p1-08-data-{trigger_cmd}"));
            let mgr = RepoManager::new_with_data_dir(env_state.clone(), data_dir.path());
            mgr.set_git_env_overrides(repo.isolated_git_envs());
            let (handle, snap0) = mgr
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo with wrapper");

            let diff = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: "brand_new.txt".to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap0.state_version,
                    index_version: snap0.index_version,
                    request_id: Some(format!("req-r5-p1-08-{trigger_cmd}")),
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &env_state,
            )
            .await
            .expect("read untracked diff");

            // 开启对目标辅助命令的阻塞触发
            fs::write(
                &cfg_path,
                format!("{real_git}\n{trigger_cmd}\n{}\n", ready_file.display()),
            )
            .expect("arm trigger cfg");

            let cancel = CancellationToken::new();
            let cancel_for_task = cancel.clone();
            let handle_for_task = handle.clone();
            let req = ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "brand_new.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: format!("op-r5-p1-08-{trigger_cmd}"),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            };

            let task = tokio::spawn(async move {
                apply_hunk(&handle_for_task, req, Some(&cancel_for_task)).await
            });

            // 等待真实辅助 Git 命令进入运行中并写下哨兵文件后再触发取消（绝不在开始前预取消）
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ready_file.exists() {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for auxiliary git command '{trigger_cmd}' to start"
                );
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            cancel.cancel();

            let err = task
                .await
                .expect("join apply_hunk task")
                .expect_err("mid-execution cancel must fail with Cancelled");
            assert_eq!(
                err.code,
                AppErrorCode::Cancelled,
                "mid-execution cancel of '{trigger_cmd}' MUST return Cancelled, got {:?}: {}",
                err.code,
                err.message
            );
        }
    });
}

/// P1-R4-09：部分克隆（promisor remote）中预览命令必须携带 `GIT_NO_LAZY_FETCH=1`，
/// 本地缺失对象时必须明确报告恢复来源不可用且绝不触发懒加载下载或写入 `.git/objects`。
#[test]
fn m12_r5_p1_09_partial_clone_preview_sets_no_lazy_fetch_and_does_not_write_objects() {
    let rt = build_test_rt();
    rt.block_on(async {
        let root = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-09-promisor");
        let bare_dir = root.path().join("remote.git");
        let seed = TempGitRepo::new("turret-m12-r5-p1-09-seed", true);
        seed.write_file("lazy.txt", b"remote-only-blob-content-123456\n");
        seed.git_ok(&["add", "lazy.txt"]);
        seed.git_ok(&["commit", "-m", "feat: add lazy blob"]);

        // 1. 断言只读辅助命令显式携带 GIT_NO_LAZY_FETCH=1 与 GIT_OPTIONAL_LOCKS=0
        let runner = ProcessRunner::new(seed.env_state.clone());
        let cmd = build_readonly_aux_git_command_for_paths(
            &runner,
            seed.path(),
            &seed.path().join(".git"),
            &seed.path().join(".git"),
            &[OsString::from("cat-file"), OsString::from("-e")],
            &seed.isolated_git_envs(),
        )
        .expect("build readonly aux git command");
        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|vv| vv.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(
            envs.iter()
                .any(|(k, v)| k == "GIT_NO_LAZY_FETCH" && v.as_deref() == Some("1")),
            "readonly aux command must set GIT_NO_LAZY_FETCH=1, envs={envs:?}"
        );
        assert!(
            envs.iter()
                .any(|(k, v)| k == "GIT_OPTIONAL_LOCKS" && v.as_deref() == Some("0")),
            "readonly aux command must set GIT_OPTIONAL_LOCKS=0"
        );

        // 2. 构造本地 bare promisor remote 并以 --no-checkout --filter=blob:none 克隆
        let bare_str = bare_dir.to_string_lossy().into_owned();
        let seed_str = seed.path().to_string_lossy().into_owned();
        let clone_bare = build_isolated_test_git_cmd(
            &seed.env_state,
            root.path(),
            &["clone", "--bare", &seed_str, &bare_str],
            &seed.isolated_git_envs(),
        )
        .output()
        .expect("clone bare");
        assert!(
            clone_bare.status.success(),
            "clone bare failed: {}",
            String::from_utf8_lossy(&clone_bare.stderr)
        );
        let allow_filter = build_isolated_test_git_cmd(
            &seed.env_state,
            &bare_dir,
            &["config", "uploadpack.allowFilter", "true"],
            &seed.isolated_git_envs(),
        )
        .output()
        .expect("enable allowFilter");
        assert!(allow_filter.status.success());

        let partial_dir = root.path().join("partial");
        let partial_str = partial_dir.to_string_lossy().into_owned();
        // 使用 --no-local 强制经 upload-pack 协商 --filter=blob:none，构造真实的未物化 promisor 局部克隆
        let partial_clone = build_isolated_test_git_cmd(
            &seed.env_state,
            root.path(),
            &[
                "clone",
                "--no-local",
                "--no-checkout",
                "--filter=blob:none",
                &bare_str,
                &partial_str,
            ],
            &seed.isolated_git_envs(),
        )
        .output()
        .expect("partial clone");
        assert!(
            partial_clone.status.success(),
            "partial clone failed: {}",
            String::from_utf8_lossy(&partial_clone.stderr)
        );

        // 用 read-tree HEAD 填充 Index 指向尚未本地物化的 blob（工作区删除该文件使其在未暂存变更中可见）
        let read_tree = build_isolated_test_git_cmd(
            &seed.env_state,
            &partial_dir,
            &["read-tree", "HEAD"],
            &seed.isolated_git_envs(),
        )
        .output()
        .expect("read-tree HEAD");
        assert!(
            read_tree.status.success(),
            "read-tree HEAD failed: {}",
            String::from_utf8_lossy(&read_tree.stderr)
        );

        // 先行断言 lazy.txt 的 blob OID 在禁用懒加载时确实尚未在本地物化（确保不是本地完整克隆假绿）
        let ls_stage = build_isolated_test_git_cmd(
            &seed.env_state,
            &partial_dir,
            &["ls-files", "--stage", "--", "lazy.txt"],
            &seed.isolated_git_envs(),
        )
        .output()
        .expect("ls-files --stage lazy.txt");
        assert!(ls_stage.status.success());
        let lazy_oid = String::from_utf8_lossy(&ls_stage.stdout)
            .split_whitespace()
            .nth(1)
            .expect("lazy.txt oid in index")
            .to_string();
        let mut no_lazy_envs = seed.isolated_git_envs();
        no_lazy_envs.push((OsString::from("GIT_NO_LAZY_FETCH"), OsString::from("1")));
        let pre_probe = build_isolated_test_git_cmd(
            &seed.env_state,
            &partial_dir,
            &["cat-file", "-e", &format!("{lazy_oid}^{{blob}}")],
            &no_lazy_envs,
        )
        .output()
        .expect("pre-probe promisor blob");
        assert!(
            !pre_probe.status.success(),
            "fixture must be a genuine partial clone where lazy.txt blob ({lazy_oid}) is missing locally"
        );

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-09-data");
        let mgr = RepoManager::new_with_data_dir(seed.env_state.clone(), data_dir.path());
        mgr.set_git_env_overrides(seed.isolated_git_envs());
        let (handle, snap0) = mgr
            .open_repo_handle(&partial_dir, None)
            .await
            .expect("open partial clone repo");

        let objects_dir = partial_dir.join(".git").join("objects");
        let objects_before = snapshot_dir_tree_bytes(&objects_dir);
        assert!(
            !objects_before.is_empty(),
            "partial clone objects dir snapshot must be non-empty before preview"
        );

        let err = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["lazy.txt".to_string()],
            },
            None,
        )
        .await
        .expect_err("partial clone preview must reject missing promisor blob without lazy fetch");
        assert!(
            err.message.contains("恢复来源不可用")
                || err.message.contains("未在本地物化")
                || err.message.contains("缺失或损坏"),
            "error must explain unavailable recovery source, got: {}",
            err.message
        );

        let objects_after = snapshot_dir_tree_bytes(&objects_dir);
        assert_eq!(
            objects_before, objects_after,
            "preview MUST NOT trigger lazy fetch or write anything into .git/objects"
        );
    });
}

/// P1-R4-10：预览未跟踪目录后新增空子目录或删除原空子目录，再提交原确认请求必须被拒绝，且目录与新增子目录均保留。
#[test]
fn m12_r5_p1_10_directory_confirmation_rejects_added_or_removed_empty_subdir() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p1-10-emptydir", true);
        repo.write_file("u/a.txt", b"child-a\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p1-10-data");
        let state = crate::AppState::with_data_dir(data_dir.path());
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state.open_repo(repo.path()).await.expect("open repo");

        // 1. 预览后新增空子目录 u/new-empty，再提交原确认请求 -> 必须拒绝且保留目录及空子目录
        let prepared = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u".to_string()],
            },
        )
        .await
        .expect("prepare u");
        assert_eq!(
            prepared.expected_targets[0].directory_entries.as_deref(),
            Some(&["u/a.txt".to_string()][..])
        );

        fs::create_dir(repo.path().join("u/new-empty")).expect("create new empty subdir");

        let err_added = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared.repo_id,
                paths: vec!["u".to_string()],
                expected_targets: prepared.expected_targets,
                operation_id: "op-r5-p1-10-added".to_string(),
                expected_state_version: prepared.state_version,
                expected_index_version: prepared.index_version,
            },
        )
        .await
        .expect_err("newly added empty subdir after preview MUST be rejected");
        assert_eq!(err_added.code, AppErrorCode::StaleState);
        assert!(repo.path().join("u/a.txt").exists());
        assert!(repo.path().join("u/new-empty").is_dir());

        // 2. 刷新后重新预览，此时目录清单包含 u/new-empty；若提交前删除 u/new-empty，同样必须拒绝
        let snap1 = state
            .repo_manager
            .get_snapshot(&snap0.repo_id, None)
            .await
            .expect("refresh snap1");
        let _ = snap1;
        let prepared2 = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u".to_string()],
            },
        )
        .await
        .expect("re-prepare u with empty subdir");
        let entries2 = prepared2.expected_targets[0]
            .directory_entries
            .as_deref()
            .expect("directory_entries");
        assert!(
            entries2.contains(&"u/new-empty".to_string())
                && entries2.contains(&"u/a.txt".to_string()),
            "directory_entries must include empty subdir, got: {entries2:?}"
        );

        fs::remove_dir(repo.path().join("u/new-empty")).expect("remove empty subdir");

        let err_removed = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared2.repo_id,
                paths: vec!["u".to_string()],
                expected_targets: prepared2.expected_targets,
                operation_id: "op-r5-p1-10-removed".to_string(),
                expected_state_version: prepared2.state_version,
                expected_index_version: prepared2.index_version,
            },
        )
        .await
        .expect_err("removed empty subdir after preview MUST be rejected");
        assert_eq!(err_removed.code, AppErrorCode::StaleState);
        assert!(repo.path().join("u/a.txt").exists());

        // 3. 再次重新预览且不做任何变动时提交 -> 正常成功回收
        let prepared3 = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["u".to_string()],
            },
        )
        .await
        .expect("prepare u final");
        let ok = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: prepared3.repo_id,
                paths: vec!["u".to_string()],
                expected_targets: prepared3.expected_targets,
                operation_id: "op-r5-p1-10-ok".to_string(),
                expected_state_version: prepared3.state_version,
                expected_index_version: prepared3.index_version,
            },
        )
        .await
        .expect("unchanged directory confirmation must succeed");
        assert!(!ok.partial_failure);
        assert!(!repo.path().join("u").exists());
    });
}

/// P2-R4-01 / P2-R5-01：POSIX 基于已钉住目录 fd 的临时文件清理无需创建任何额外哨兵文件，
/// 且在原节点移走保留（杜绝 inode 复用）后原地新建同名外部文件时，即使父目录设为只读 `0o555` 也无需写目录创建哨兵、直接返回 `Ok(false)` 且绝不误删外部文件。
#[test]
fn m12_r5_p2_01_posix_temp_cleanup_uses_no_sentinel_and_preserves_foreign_inode() {
    let dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p2-01-cleanup");
    let pinned = platform::open_pinned_directory_nofollow(dir.path()).expect("pin dir");

    // 1. 身份匹配时直接清理临时文件且全程绝不创建任何短暂清理哨兵（P2-R6-01：macOS 用内核 ACL `deny add_file` 禁止新建任何文件但保留 delete_child，从内核层证明整个清理期间从未创建过短暂哨兵）
    let (tmp_info, tmp_file) = pinned
        .create_child_file_exclusive_nofollow(".turret-r5-tmp-a")
        .expect("create tmp a");
    struct ClearDirAclGuard<'a>(&'a Path, bool);
    impl Drop for ClearDirAclGuard<'_> {
        fn drop(&mut self) {
            if self.1 {
                let _ = std::process::Command::new("/bin/chmod")
                    .args(["-N"])
                    .arg(self.0)
                    .status();
            }
        }
    }
    let acl_enforced = if platform::current_platform() == PlatformTarget::MacOs {
        let out = std::process::Command::new("/bin/chmod")
            .args(["+a", "group:everyone deny add_file"])
            .arg(dir.path())
            .output()
            .expect("invoke /bin/chmod +a on macOS");
        assert!(
            out.status.success(),
            "P2-R7-01: macOS /bin/chmod +a deny add_file MUST succeed so sentinel-creation guard is genuinely verified; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        true
    } else {
        eprintln!(
            "[M12-ENV-UNSUPPORTED] 非 macOS 平台跳过 /bin/chmod +a deny add_file 内核 ACL 哨兵反证"
        );
        false
    };
    let _acl_guard = ClearDirAclGuard(dir.path(), acl_enforced);
    if acl_enforced {
        // 反证内核确实已禁止在目录中创建任何新文件（若清理尝试建短暂哨兵必然 EACCES）
        let probe_create = fs::File::create(dir.path().join(".turret-probe-sentinel-blocked"));
        assert!(
            probe_create.is_err(),
            "macOS deny add_file ACL must block creating any file in directory during cleanup"
        );
    }
    pinned
        .dispose_open_child_file_handle(".turret-r5-tmp-a", tmp_info.identity, tmp_file)
        .expect("dispose open tmp a must succeed without creating any sentinel file");
    drop(_acl_guard);
    assert!(!dir.path().join(".turret-r5-tmp-a").exists());
    for entry in fs::read_dir(dir.path()).expect("read dir") {
        let name = entry
            .expect("read dir entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        assert!(
            !name.contains(".turret-tmp-cleanup-"),
            "must never create cleanup sentinel file, found: {name}"
        );
    }

    // 2. P2-R5-01：将原节点重命名移走并保留（确保原 inode 持续被占用、绝对无法被复用），再原地新建同名外部文件
    let (tmp_info2, tmp_file2) = pinned
        .create_child_file_exclusive_nofollow(".turret-r5-tmp-b")
        .expect("create tmp b");
    drop(tmp_file2);
    let kept_orig = dir.path().join(".turret-r5-tmp-b-kept-orig");
    fs::rename(dir.path().join(".turret-r5-tmp-b"), &kept_orig)
        .expect("move original node aside to prevent inode reuse");
    let foreign_path = dir.path().join(".turret-r5-tmp-b");
    fs::write(&foreign_path, b"foreign-owner-data\n").expect("plant foreign file at same name");
    let foreign_id = platform::symlink_file_identity(&foreign_path).expect("foreign id");
    assert_ne!(
        foreign_id, tmp_info2.identity,
        "foreign file must have a strictly distinct inode identity"
    );

    // 在 POSIX 下将父目录临时设为只读 0o555：证明核验外部身份并拒绝删除全程不创建任何哨兵文件（若尝试创建哨兵会直接 EACCES）
    struct DirModeRestore<'a>(&'a Path);
    impl Drop for DirModeRestore<'_> {
        fn drop(&mut self) {
            let _ = platform::set_file_mode(self.0, 0o755);
        }
    }
    let _restore = DirModeRestore(dir.path());
    if platform::current_platform() != PlatformTarget::Windows {
        platform::set_file_mode(dir.path(), 0o555).expect("set dir readonly 0o555");
    }

    let removed = pinned
        .unlink_child_if_identity_matches(".turret-r5-tmp-b", tmp_info2.identity)
        .expect("identity-mismatch check must succeed cleanly without creating sentinel files");
    assert!(
        !removed,
        "foreign inode must NOT be unlinked when identity does not match"
    );
    assert_eq!(
        fs::read(&foreign_path).expect("foreign file must survive"),
        b"foreign-owner-data\n"
    );
    drop(_restore);
    let _ = fs::remove_file(&kept_orig);
}
