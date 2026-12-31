//! M1.2 Wave 3A 第 5 轮精准收口回归测试（逐一覆盖 5 项 P0 + 4 项 P1 = 9 项真实产品缺陷）：
//! - W3A-R4-P0-01：Pop 三方恢复分支（同文件非重叠修改 + `apply.whitespace=fix`）保留独有暂存行尾双空格，且篡改为 B'（既非 HEAD 亦非写前 Index）时拦截 Drop；
//! - W3A-R4-P0-02：Stash Apply / Pop 在 `merge.directoryRenames=true` 目录迁移落点存在 ignored 文件时写前拦截且晚到冻结同样拦截；
//! - W3A-R4-P0-03：多提交 Revert Continue 保护后续提交写入路径（含 ignored 冲突与不可预演 sequencer fail-closed），拒绝后 HEAD/Index/ignored 原样不动；
//! - W3A-R4-P0-04：双 linked worktree、双 Turret 写队列并发 Stash Drop/Pop 与 Save 按规范 `common_dir` 互斥的双向确定性屏障回归；
//! - W3A-R4-P0-05：静态空前缀 `url.<base>.insteadOf = ""` 重写拦截，双初始同 OID 独立 bare 仓零写入验证；
//! - W3A-R4-P1-01：已启动本地写进程 `Ok(CommandOutput)` 的超时、流排空超时、信号终止全路径补全写入不确定性与权威重扫结论；
//! - W3A-R4-P1-02：存在无关未跟踪与 ignored 文件时 Hard Reset / Stash Apply 合法文件/符号链接转目录成功，且未跟踪文件祖先仍严格拒绝；
//! - W3A-R4-P1-03：干净 Git LFS（clean/smudge 过滤）工作区可正常执行 Hard Reset，真实修改或临写前修改 LFS 文件均拦截；
//! - W3A-R4-P1-04：强推地址锁定兼容 Git < 2.46（无既有 pushurl 直接锁定成功；既有 pushurl 且旧版 Git 无法清空时启动推送前拒绝且 0 次 push）。

use super::*;
use crate::env_fix::{set_next_post_spawn_fault_for_test, ProcessRunnerPostSpawnFault};
use crate::ipc::{
    ForcePushWithLeaseRequest, ResetCommitRequest, ResetMode, RevertAbortRequest,
    RevertCommitRequest, RevertContinueRequest, StashApplyRequest, StashDropRequest,
    StashDropStatus, StashListRequest, StashPopRequest, StashSaveRequest, SyncAuthMode,
};
use std::sync::mpsc;

/// 编译零依赖跨平台测试用 Git LFS 指针 clean 过滤器可执行程序（零平台 `#[cfg]`，无外部 Python / git-lfs 依赖）
fn build_cross_platform_test_lfs_clean_binary_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-r5-lfs-clean-build");
        let src_path = build_dir.path().join("lfs_clean.rs");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let out_path = build_dir
            .path()
            .join(if is_windows { "lfs-clean.exe" } else { "lfs-clean" });
        let source = r#"use std::io::{self, Read, Write};

fn fnv1a_256_hex(data: &[u8]) -> String {
    let seeds: [u64; 4] = [
        0xcbf2_9ce4_8422_2325,
        0x1000_0000_01b3_a5c7,
        0x9e37_79b9_7f4a_7c15,
        0x6a09_e667_f3bc_c908,
    ];
    let mut out = String::with_capacity(64);
    for (idx, &seed) in seeds.iter().enumerate() {
        let mut h = seed ^ ((data.len() as u64).wrapping_mul(idx as u64 + 1));
        for &b in data {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        out.push_str(&format!("{h:016x}"));
    }
    out
}

fn main() {
    let mut buf = Vec::new();
    io::stdin().read_to_end(&mut buf).expect("read stdin");
    if buf.starts_with(b"version https://git-lfs.github.com/spec/v1\n") {
        io::stdout().write_all(&buf).expect("write passthrough pointer");
        return;
    }
    let hex = fnv1a_256_hex(&buf);
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{hex}\nsize {}\n",
        buf.len()
    );
    io::stdout()
        .write_all(pointer.as_bytes())
        .expect("write pointer");
}
"#;
        fs::write(&src_path, source).expect("write lfs_clean.rs");
        let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
            if is_windows {
                OsString::from("rustc.exe")
            } else {
                OsString::from("rustc")
            }
        });
        let status = std::process::Command::new(rustc_bin)
            .args([
                OsString::from("--edition=2021"),
                src_path.as_os_str().to_os_string(),
                OsString::from("-o"),
                out_path.as_os_str().to_os_string(),
            ])
            .status()
            .expect("compile test lfs clean helper");
        assert!(status.success(), "compiling test lfs clean helper failed");
        fs::read(&out_path).expect("read compiled test lfs clean helper")
    })
}

/// 编译零依赖跨平台 Git 2.45 行为模拟包装器（模拟 Git < 2.46 对 `remote.<name>.pushurl=` 追加空地址而非清空，并记录 push 调用次数）
fn build_cross_platform_git_pre_246_sim_binary_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-r5-git245-sim-build");
        let src_path = build_dir.path().join("git245_sim.rs");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let out_path = build_dir
            .path()
            .join(if is_windows { "git.exe" } else { "git" });
        let source = r#"use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::process::{Command, Stdio};

fn main() {
    let exe = env::current_exe().expect("resolve sim exe");
    let cfg_path = exe.parent().expect("sim dir").join("git245_sim.cfg");
    let cfg_raw = fs::read_to_string(&cfg_path).expect("read git245_sim.cfg");
    let mut lines = cfg_raw.lines();
    let real_git = lines.next().expect("real_git").trim().to_string();
    let push_log = lines.next().expect("push_log").trim().to_string();

    let args: Vec<String> = env::args().skip(1).collect();

    if args.iter().any(|a| a == "push") {
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&push_log)
            .expect("open push log");
        let _ = writeln!(f, "push");
    }

    // 模拟 Git 2.45：当命令携带空值 `remote.<name>.pushurl=`（含 -c 或 GIT_CONFIG_COUNT）调用 `remote get-url --push --all` 时，
    // 按 Git 2.45 真实语义追加空地址而非清空，返回原地址 + 空行 + 覆盖地址
    let is_get_push_all = args.windows(4).any(|w| {
        w[0] == "remote" && w[1] == "get-url" && w[2] == "--push" && w[3] == "--all"
    });
    let has_empty_pushurl_cli = args.windows(2).any(|w| {
        w[0] == "-c" && w[1].starts_with("remote.") && w[1].ends_with(".pushurl=")
    });
    let mut has_empty_pushurl_env = false;
    if let Ok(count_str) = env::var("GIT_CONFIG_COUNT") {
        if let Ok(count) = count_str.parse::<usize>() {
            for i in 0..count {
                let k = env::var(format!("GIT_CONFIG_KEY_{i}")).unwrap_or_default();
                let v = env::var(format!("GIT_CONFIG_VALUE_{i}")).unwrap_or_default();
                if k.starts_with("remote.") && k.ends_with(".pushurl") && v.is_empty() {
                    has_empty_pushurl_env = true;
                }
            }
        }
    }

    if is_get_push_all && (has_empty_pushurl_cli || has_empty_pushurl_env) {
        let out = Command::new(&real_git)
            .args(&args)
            .output()
            .expect("run real git for sim");
        if out.status.success() {
            let locked = String::from_utf8_lossy(&out.stdout).trim().to_string();
            // Git 2.45 将原有 pushurl、空字符串 pushurl=、新 pushurl 依次追加输出
            let simulated = format!("{locked}\n\n{locked}\n");
            let _ = std::io::stdout().write_all(simulated.as_bytes());
            std::process::exit(0);
        }
        let _ = std::io::stderr().write_all(&out.stderr);
        std::process::exit(out.status.code().unwrap_or(1));
    }

    let status = Command::new(&real_git)
        .args(env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .expect("spawn real git");
    std::process::exit(status.code().unwrap_or(1));
}
"#;
        fs::write(&src_path, source).expect("write git245_sim.rs");
        let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
            if is_windows {
                OsString::from("rustc.exe")
            } else {
                OsString::from("rustc")
            }
        });
        let status = std::process::Command::new(rustc_bin)
            .args([
                OsString::from("--edition=2021"),
                src_path.as_os_str().to_os_string(),
                OsString::from("-o"),
                out_path.as_os_str().to_os_string(),
            ])
            .status()
            .expect("compile git245 sim helper");
        assert!(status.success(), "compiling git245 sim helper failed");
        fs::read(&out_path).expect("read compiled git245 sim helper")
    })
}

/// W3A-R4-P0-01：Pop 三方恢复分支验证独有暂存内容（A→B→C 中的 B，含 Markdown 行尾双空格）在 `apply.whitespace=fix` 下完整保留，
/// 且当三方恢复后 Index 内容被改写为既非 HEAD 亦非写前 Index 的 B' 时必须拒绝 Drop 并保留原 Stash。
#[test]
fn r5_p0_01_stash_pop_three_way_preserves_unique_staged_whitespace_and_blocks_drift_before_drop() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p001-3way-ws", true);
        let base_lines: Vec<String> = (1..=18).map(|i| format!("line {i}\n")).collect();
        repo.write_file("doc.md", base_lines.concat().as_bytes());
        repo.git_ok(&["add", "doc.md"]);
        repo.git_ok(&["commit", "-m", "feat: base 18-line doc.md"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p001-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 构造 A -> B（第 2 行含 Markdown 行尾双空格）-> C
        let mut lines_b = base_lines.clone();
        lines_b[1] = "line 2 staged B with markdown break  \n".to_string();
        repo.write_file("doc.md", lines_b.concat().as_bytes());
        repo.git_ok(&["add", "doc.md"]);

        let mut lines_c = base_lines.clone();
        lines_c[1] = "line 2 worktree C final\n".to_string();
        repo.write_file("doc.md", lines_c.concat().as_bytes());

        let snap_save = handle.refresh_snapshot(None).await.expect("refresh save");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_save.repo_id.clone(),
                message: Some("R5-P0-01 三方独有暂存行尾空格".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r5-p001-save-1".to_string(),
                expected_state_version: snap_save.state_version,
                expected_index_version: snap_save.index_version,
            },
        )
        .await
        .expect("save A-B-C stash");
        let stash_oid_1 = saved.created_stash_oid.expect("stash oid 1");

        // 在当前分支修改距离较远的第 14 行并提交（触发三方恢复分支），同时配置 `apply.whitespace=fix`
        let mut lines_head = base_lines.clone();
        lines_head[13] = "line 14 head branch non-overlapping change\n".to_string();
        repo.write_file("doc.md", lines_head.concat().as_bytes());
        repo.git_ok(&["add", "doc.md"]);
        repo.git_ok(&["commit", "-m", "feat: modify line 14 on HEAD"]);
        repo.git_ok(&["config", "--local", "apply.whitespace", "fix"]);

        // 1. 正常执行 restoreIndex=true 的 Pop：必须禁止自动修正行尾双空格，精确验证通过并删除原 Stash
        let snap_pop1 = handle.refresh_snapshot(None).await.expect("refresh pop 1");
        let pop_ok = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_pop1.repo_id.clone(),
                expected_stash_oid: stash_oid_1,
                restore_index: true,
                operation_id: "op-r5-p001-pop-preserve-ws".to_string(),
                expected_state_version: snap_pop1.state_version,
                expected_index_version: snap_pop1.index_version,
            },
        )
        .await
        .expect("three-way pop with apply.whitespace=fix MUST preserve trailing double spaces and succeed");
        assert!(pop_ok.stash_dropped);
        assert!(!pop_ok.stash_preserved);
        assert_eq!(pop_ok.drop_status, StashDropStatus::Dropped);
        assert!(pop_ok.drop_error.is_none());

        let index_content = repo.git_stdout(&["show", ":doc.md"]);
        let idx_lines: Vec<&str> = index_content.lines().collect();
        assert_eq!(
            idx_lines.get(1).copied(),
            Some("line 2 staged B with markdown break  "),
            "Index line 2 MUST preserve exact trailing double spaces of staged B"
        );
        assert_eq!(
            idx_lines.get(13).copied(),
            Some("line 14 head branch non-overlapping change"),
            "Index line 14 MUST preserve HEAD non-overlapping change"
        );
        let wt_content = String::from_utf8(repo.read_file("doc.md")).expect("utf8 doc.md");
        let wt_lines: Vec<&str> = wt_content.lines().collect();
        assert_eq!(wt_lines.get(1).copied(), Some("line 2 worktree C final"));
        assert_eq!(
            wt_lines.get(13).copied(),
            Some("line 14 head branch non-overlapping change")
        );

        // 2. 反向验证：再次构造三方场景，在 after_apply_before_probe 将 Index 第 2 行改为 B'（去掉行尾双空格；
        //    B' 既不同于 HEAD 也不同于写前 Index！）-> 隔离 Index 精确验证必须拦截 Drop 并保留备份！
        repo.git_ok(&["reset", "--hard", "HEAD~1"]);
        repo.write_file("doc.md", lines_b.concat().as_bytes());
        repo.git_ok(&["add", "doc.md"]);
        repo.write_file("doc.md", lines_c.concat().as_bytes());
        let snap_save2 = handle.refresh_snapshot(None).await.expect("refresh save 2");
        let saved2 = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_save2.repo_id.clone(),
                message: Some("R5-P0-01 三方 B' 篡改拦截".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r5-p001-save-2".to_string(),
                expected_state_version: snap_save2.state_version,
                expected_index_version: snap_save2.index_version,
            },
        )
        .await
        .expect("save second stash");
        let stash_oid_2 = saved2.created_stash_oid.expect("stash oid 2");

        repo.write_file("doc.md", lines_head.concat().as_bytes());
        repo.git_ok(&["add", "doc.md"]);
        repo.git_ok(&["commit", "-m", "feat: modify line 14 on HEAD again"]);

        let mut lines_b_prime = lines_head.clone();
        lines_b_prime[1] = "line 2 staged B with markdown break\n".to_string(); // 去掉末尾两空格 -> B'
        let b_prime_bytes = lines_b_prime.concat().into_bytes();

        let snap_pop2 = handle.refresh_snapshot(None).await.expect("refresh pop 2");
        let token = handle.session_token();
        let rp = repo.path().to_path_buf();
        let env_st = repo.env_state.clone();
        let iso_envs = repo.isolated_git_envs();

        let pop_tampered = stash_pop_with_hooks(
            &handle,
            &token,
            StashPopRequest {
                repo_id: snap_pop2.repo_id.clone(),
                expected_stash_oid: stash_oid_2.clone(),
                restore_index: true,
                operation_id: "op-r5-p001-pop-b-prime-blocked".to_string(),
                expected_state_version: snap_pop2.state_version,
                expected_index_version: snap_pop2.index_version,
            },
            None,
            StashApplyPopTestHooks {
                after_apply_before_probe: Some(Box::new(move || {
                    // 将 Index 中 doc.md 替换为去掉行尾双空格的 B'（不同于 HEAD、写前 Index 与预期 B）
                    let mut hash_cmd = build_isolated_test_git_cmd(
                        &env_st,
                        &rp,
                        &["hash-object", "-w", "--stdin"],
                        &iso_envs,
                    );
                    hash_cmd.stdin(std::process::Stdio::piped());
                    hash_cmd.stdout(std::process::Stdio::piped());
                    let mut child = hash_cmd.spawn().expect("spawn hash-object");
                    {
                        let mut stdin = child.stdin.take().expect("stdin");
                        use std::io::Write;
                        stdin.write_all(&b_prime_bytes).expect("write b prime");
                    }
                    let out = child.wait_with_output().expect("wait hash-object");
                    assert!(out.status.success());
                    let b_prime_oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let upd = build_isolated_test_git_cmd(
                        &env_st,
                        &rp,
                        &[
                            "update-index",
                            "--cacheinfo",
                            "100644",
                            &b_prime_oid,
                            "doc.md",
                        ],
                        &iso_envs,
                    )
                    .output()
                    .expect("update-index to B'");
                    assert!(upd.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("pop with tampered B' MUST skip drop and preserve stash");
        assert!(!pop_tampered.stash_dropped);
        assert!(pop_tampered.stash_preserved);
        assert_eq!(pop_tampered.drop_status, StashDropStatus::Preserved);
        let drop_err = pop_tampered
            .drop_error
            .as_ref()
            .expect("B' mismatch MUST populate structured drop_error");
        assert_eq!(drop_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            drop_err.details.as_ref().expect("drop_error details")["reason"],
            "stash_pop_index_restore_verification_failed"
        );
        let list_after = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_pop2.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes");
        assert_eq!(list_after.stashes.len(), 1);
        assert_eq!(list_after.stashes[0].stash_oid, stash_oid_2);

        d0.assert_decoy_untouched();
    });
}

/// W3A-R4-P0-02：Stash Apply / Pop 在 `merge.directoryRenames=true` 目录迁移落点存在 ignored 文件时必须拒绝执行，
/// 保护目标路径 `new/local.dat` 字节零变动并保留原 Stash。
#[test]
fn r5_p0_02_stash_apply_and_pop_protect_ignored_file_at_directory_rename_destination() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p002-dir-rename", true);
        repo.write_file(".gitignore", b"*.dat\n");
        repo.write_file("old/a.txt", b"file a body\n");
        repo.write_file("old/b.txt", b"file b body\n");
        repo.git_ok(&["add", ".gitignore", "old/a.txt", "old/b.txt"]);
        repo.git_ok(&["commit", "-m", "feat: base old directory"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p002-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 在 Stash 中新增受跟踪文件 `old/local.dat`
        repo.write_file("old/local.dat", b"stash new tracked file\n");
        repo.git_ok(&["add", "-f", "old/local.dat"]);
        let snap_save = handle.refresh_snapshot(None).await.expect("refresh save");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_save.repo_id.clone(),
                message: Some("R5-P0-02 新增 old/local.dat".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r5-p002-save".to_string(),
                expected_state_version: snap_save.state_version,
                expected_index_version: snap_save.index_version,
            },
        )
        .await
        .expect("save stash");
        let stash_oid = saved.created_stash_oid.expect("stash oid");

        // 当前分支将 `old/a.txt`、`old/b.txt` 移至 `new/a.txt`、`new/b.txt` 并启用 `merge.directoryRenames=true`
        fs::create_dir_all(repo.path().join("new")).expect("mkdir new");
        repo.git_ok(&["mv", "old/a.txt", "new/a.txt"]);
        repo.git_ok(&["mv", "old/b.txt", "new/b.txt"]);
        if repo.path().join("old").exists() {
            let _ = fs::remove_dir_all(repo.path().join("old"));
        }
        repo.git_ok(&["commit", "-m", "refactor: move old/ to new/"]);
        repo.git_ok(&["config", "--local", "merge.directoryRenames", "true"]);

        // 在目录迁移后的目标位置放置用户本地 ignored 文件 `new/local.dat`
        repo.write_file("new/local.dat", b"precious user ignored local data\n");

        // 1. Apply 必须写前拒绝，绝不覆盖 `new/local.dat`
        let snap_apply = handle.refresh_snapshot(None).await.expect("refresh apply");
        let apply_err = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_apply.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: false,
                operation_id: "op-r5-p002-apply".to_string(),
                expected_state_version: snap_apply.state_version,
                expected_index_version: snap_apply.index_version,
            },
        )
        .await
        .expect_err("Apply MUST reject overwriting ignored file at directory-rename destination");
        assert_eq!(apply_err.code, AppErrorCode::RepoConflict);
        let apply_d = apply_err.details.as_ref().expect("apply details");
        assert_eq!(
            apply_d["reason"],
            "stash_apply_would_overwrite_untracked_or_ignored"
        );
        assert!(
            apply_d["conflictingPaths"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "new/local.dat")),
            "conflictingPaths MUST report directory-rename target new/local.dat: {apply_d:?}"
        );
        assert_eq!(
            repo.read_file("new/local.dat"),
            b"precious user ignored local data\n"
        );

        // 2. Pop 必须写前拒绝，绝不覆盖 `new/local.dat` 且保留原 Stash
        let snap_pop = handle.latest_snapshot();
        let pop_err = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_pop.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: false,
                operation_id: "op-r5-p002-pop".to_string(),
                expected_state_version: snap_pop.state_version,
                expected_index_version: snap_pop.index_version,
            },
        )
        .await
        .expect_err("Pop MUST reject overwriting ignored file at directory-rename destination");
        assert_eq!(pop_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            pop_err.details.as_ref().expect("pop details")["reason"],
            "stash_apply_would_overwrite_untracked_or_ignored"
        );
        assert_eq!(
            repo.read_file("new/local.dat"),
            b"precious user ignored local data\n"
        );

        // 3. 预检时移走 `new/local.dat`，在 before_spawn 晚到写入 `new/local.dat` -> 冻结集合必须拦截！
        fs::remove_file(repo.path().join("new").join("local.dat")).expect("rm new/local.dat");
        let snap_late = handle.refresh_snapshot(None).await.expect("refresh late");
        let token = handle.session_token();
        let rp = repo.path().to_path_buf();
        let late_err = stash_apply_with_hooks(
            &handle,
            &token,
            StashApplyRequest {
                repo_id: snap_late.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: false,
                operation_id: "op-r5-p002-apply-late".to_string(),
                expected_state_version: snap_late.state_version,
                expected_index_version: snap_late.index_version,
            },
            None,
            StashApplyPopTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(
                        rp.join("new").join("local.dat"),
                        b"late ignored at renamed dest\n",
                    )
                    .expect("write late new/local.dat");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("before_spawn late ignored at renamed dest MUST be blocked");
        assert_eq!(late_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            late_err.details.as_ref().expect("late details")["reason"],
            "protected_worktree_path_drifted_before_spawn"
        );
        assert_eq!(
            repo.read_file("new/local.dat"),
            b"late ignored at renamed dest\n"
        );

        let list = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_apply.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes");
        assert_eq!(list.stashes.len(), 1);
        assert_eq!(list.stashes[0].stash_oid, stash_oid);

        d0.assert_decoy_untouched();
    });
}

/// W3A-R4-P0-03：多提交 Revert Continue 必须保护后续提交的写入路径，遇到 ignored 覆盖或不可可靠预演的 sequencer 选项时拒绝继续，
/// 并严格保持 HEAD、Index、sequencer 与 ignored 文件原样不动；移除冲突 ignored 后正常继续完成。
#[test]
fn r5_p0_03_multi_commit_revert_continue_protects_subsequent_ignored_paths_and_rejects_unverifiable() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p003-multi-rev", true);
        repo.write_file(".gitignore", b"*.ign\n");
        repo.write_file("a.txt", b"a0\n");
        repo.write_file("secret.ign", b"old tracked secret\n");
        repo.git_ok(&["add", "-f", ".gitignore", "a.txt", "secret.ign"]);
        repo.git_ok(&["commit", "-m", "feat: c0 base"]);

        // C1：修改 a.txt
        repo.write_file("a.txt", b"a1-from-c1\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c1 modify a.txt"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // C2：删除此前跟踪的 secret.ign（后续 revert C2 将重新恢复 secret.ign）
        repo.git_ok(&["rm", "secret.ign"]);
        repo.git_ok(&["commit", "-m", "feat: c2 remove secret.ign"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // C3：再次修改 a.txt 制造与 C1 的冲突
        repo.write_file("a.txt", b"a3-conflicts-with-c1\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c3 conflict a.txt"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 启动多提交 Revert（C1 冲突停下，sequencer/todo 剩余 C1 与 C2）
        let multi_out = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["revert", "--no-edit", &c1_oid, &c2_oid],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("run multi-commit revert");
        assert!(
            !multi_out.status.success(),
            "multi-commit revert must pause on c1 conflict"
        );
        assert!(repo.path().join(".git").join("REVERT_HEAD").is_file());
        assert!(repo
            .path()
            .join(".git")
            .join("sequencer")
            .join("todo")
            .is_file());

        // 用户解决第一个提交 C1 的冲突并暂存
        repo.write_file("a.txt", b"a-resolved-for-c1\n");
        repo.git_ok(&["add", "a.txt"]);

        // 工作区存在包含本地数据的 ignored 文件 secret.ign
        repo.write_file("secret.ign", b"precious local ignored secret\n");

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p003-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap_before) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        assert_eq!(snap_before.operation_kind, RepoOperationKind::Reverting);
        assert_eq!(snap_before.conflict_count, 0);

        let index_bytes_before = fs::read(repo.path().join(".git").join("index")).expect("index");
        let todo_before =
            fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo");

        // 1. Continue 必须因后续提交 C2 将覆盖 ignored `secret.ign` 而被拒绝
        let cont_err = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap_before.repo_id.clone(),
                operation_id: "op-r5-p003-continue-blocked-ignored".to_string(),
                expected_state_version: snap_before.state_version,
                expected_index_version: Some(snap_before.index_version),
            },
        )
        .await
        .expect_err("multi-commit Revert Continue MUST reject overwriting subsequent ignored file");
        assert_eq!(cont_err.code, AppErrorCode::RepoConflict);
        let d = cont_err.details.as_ref().expect("details");
        assert_eq!(
            d["reason"],
            "revert_continue_would_overwrite_untracked_or_ignored"
        );
        assert!(
            d["conflictingPaths"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "secret.ign")),
            "conflictingPaths must contain secret.ign: {d:?}"
        );
        // 严格断言：HEAD、Index、sequencer 与 ignored 文件全部原样不动！
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
        assert_eq!(
            fs::read(repo.path().join(".git").join("index")).expect("index after"),
            index_bytes_before,
            "Index bytes MUST remain identical when Continue is rejected"
        );
        assert_eq!(
            fs::read(repo.path().join(".git").join("sequencer").join("todo")).expect("todo after"),
            todo_before
        );
        assert_eq!(
            repo.read_file("secret.ign"),
            b"precious local ignored secret\n"
        );

        // 2. 不可可靠预演场景（sequencer/opts 包含自定义合并策略）-> 必须 fail-closed 拒绝且全部状态零变动
        let opts_path = repo.path().join(".git").join("sequencer").join("opts");
        fs::write(&opts_path, b"[options]\n\tstrategy = ours\n").expect("write custom opts");
        let snap_opts = handle.refresh_snapshot(None).await.expect("refresh opts");
        let opts_err = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap_opts.repo_id.clone(),
                operation_id: "op-r5-p003-continue-unverifiable-opts".to_string(),
                expected_state_version: snap_opts.state_version,
                expected_index_version: Some(snap_opts.index_version),
            },
        )
        .await
        .expect_err("multi-commit Revert Continue with unsupported strategy opts MUST fail-closed");
        assert_eq!(opts_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            opts_err.details.as_ref().expect("opts details")["reason"],
            "revert_continue_subsequent_steps_unverifiable"
        );
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);
        assert_eq!(
            repo.read_file("secret.ign"),
            b"precious local ignored secret\n"
        );
        fs::remove_file(&opts_path).expect("rm opts");

        // 3. 移除冲突的 ignored 文件后，正常多提交 Revert Continue 应顺利完成 C1 与 C2 两个 Revert 提交
        fs::remove_file(repo.path().join("secret.ign")).expect("rm secret.ign");
        let snap_clean = handle.refresh_snapshot(None).await.expect("refresh clean");
        let ok_resp = crate::commands::repo_revert_continue_in_state(
            &app_state,
            RevertContinueRequest {
                repo_id: snap_clean.repo_id.clone(),
                operation_id: "op-r5-p003-continue-ok".to_string(),
                expected_state_version: snap_clean.state_version,
                expected_index_version: Some(snap_clean.index_version),
            },
        )
        .await
        .expect("multi-commit Revert Continue without ignored conflict MUST succeed");
        assert!(!ok_resp.has_conflicts);
        assert_eq!(ok_resp.snapshot.operation_kind, RepoOperationKind::None);
        assert_eq!(repo.read_file("a.txt"), b"a-resolved-for-c1\n");
        assert_eq!(repo.read_file("secret.ign"), b"old tracked secret\n");

        d0.assert_decoy_untouched();
    });
}

/// W3A-R4-P0-04：双 linked worktree、双 Turret 写队列并发 Stash Drop 与 Save 按规范 `common_dir` 互斥，
/// 双向确定性屏障验证 S3/S4 绝不被误删且目标 Stash 精确删除。
#[test]
fn r5_p0_04_cross_linked_worktree_concurrent_stash_ops_serialized_by_common_dir() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p004-wt-main", true);
        let wt_guard = ExclusiveTempDir::new_or_panic("turret-m12-r5-p004-wt-linked");
        let linked_wt_path = wt_guard.path().join("linked-wt");
        repo.git_ok(&[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            &linked_wt_path.to_string_lossy(),
        ]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p004-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle_a, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open main worktree A");
        let (handle_b, _) = app_state
            .repo_manager
            .open_repo_handle(&linked_wt_path, None)
            .await
            .expect("open linked worktree B");
        assert_ne!(
            handle_a.repo_id(),
            handle_b.repo_id(),
            "main worktree and linked worktree MUST have distinct per-gitdir repo_id write queues"
        );

        // 先创建 S1、S2（共享 refs/stash 栈为 [S2, S1]）
        repo.write_file("tracked.txt", b"stash S1 payload\n");
        let snap1 = handle_a.refresh_snapshot(None).await.expect("refresh S1");
        let s1 = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("S1".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r5-p004-save-s1".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save S1")
        .created_stash_oid
        .expect("S1 oid");

        repo.write_file("tracked.txt", b"stash S2 payload\n");
        let snap2 = handle_a.refresh_snapshot(None).await.expect("refresh S2");
        let s2 = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("S2".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r5-p004-save-s2".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect("save S2")
        .created_stash_oid
        .expect("S2 oid");

        // 方向 1：A 持 common_dir 互斥锁在 Drop(S2) 的 before_lock 窗口内通知 B 并发 Save(S3)，
        // B 必须等待 A 释放 common_dir 互斥锁后才进入临界区，最终 S2 被精准删除、S3 完好保留！
        fs::write(linked_wt_path.join("tracked.txt"), b"stash S3 from wt B\n").expect("write wt B");
        let snap_a_drop = handle_a.refresh_snapshot(None).await.expect("refresh A");
        let snap_b_save = handle_b.refresh_snapshot(None).await.expect("refresh B");
        let token_a = handle_a.session_token();

        let (a_entered_tx, a_entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (b_started_tx, b_started_rx) = mpsc::channel::<()>();
        let b_finished_flag = Arc::new(AtomicBool::new(false));
        let b_finished_in_hook = Arc::clone(&b_finished_flag);

        let handle_a_task = Arc::clone(&handle_a);
        let s2_for_drop = s2.clone();
        let drop_a_join = tokio::spawn(async move {
            stash_drop_with_hooks(
                &handle_a_task,
                &token_a,
                StashDropRequest {
                    repo_id: snap_a_drop.repo_id,
                    expected_stash_oid: s2_for_drop,
                    operation_id: "op-r5-p004-wt-a-drop-s2".to_string(),
                    expected_state_version: snap_a_drop.state_version,
                    expected_index_version: snap_a_drop.index_version,
                },
                None,
                StashDropTestHooks {
                    before_lock: Some(Box::new(move || {
                        let _ = a_entered_tx.send(());
                        let _ = b_started_rx.recv_timeout(Duration::from_secs(5));
                        // 给予 B 足够时间尝试抢占 common_dir 锁，若未互斥则 B 会立刻写完 refs/stash 并置位
                        std::thread::sleep(Duration::from_millis(120));
                        assert!(
                            !b_finished_in_hook.load(Ordering::Acquire),
                            "linked worktree B Save MUST be serialized behind worktree A Drop on shared common_dir"
                        );
                    })),
                    ..Default::default()
                },
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(5), a_entered_rx)
            .await
            .expect("timeout waiting A entering drop critical section")
            .expect("A dropped channel before entering drop critical section");
        let token_b = handle_b.session_token();
        let handle_b_task = Arc::clone(&handle_b);
        let b_finished_in_task = Arc::clone(&b_finished_flag);
        let save_b_join = tokio::spawn(async move {
            let _ = b_started_tx.send(());
            let res = stash_save_for_session(
                &handle_b_task,
                &token_b,
                StashSaveRequest {
                    repo_id: snap_b_save.repo_id,
                    message: Some("S3 from linked worktree B".to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: "op-r5-p004-wt-b-save-s3".to_string(),
                    expected_state_version: snap_b_save.state_version,
                    expected_index_version: snap_b_save.index_version,
                },
                None,
            )
            .await;
            b_finished_in_task.store(true, Ordering::Release);
            res
        });

        let drop_a_resp = drop_a_join
            .await
            .expect("join drop A")
            .expect("drop S2 MUST succeed");
        let save_b_resp = save_b_join
            .await
            .expect("join save B")
            .expect("save S3 MUST succeed");
        assert!(drop_a_resp.stash_dropped);
        let s3 = save_b_resp.created_stash_oid.expect("S3 oid");

        let list_mid = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: handle_a.repo_id().to_string(),
            },
        )
        .await
        .expect("list after direction 1");
        let mid_oids: Vec<String> = list_mid
            .stashes
            .iter()
            .map(|e| e.stash_oid.clone())
            .collect();
        assert_eq!(
            mid_oids,
            vec![s3.clone(), s1.clone()],
            "S3 MUST be preserved and S2 precisely dropped"
        );

        // 方向 2：B 持 common_dir 互斥锁在 Save(S4) 的 before_spawn 窗口内通知 A 并发 Drop(S3)，
        // A 必须等待 B 完成 S4 后进入临界区定位到新序号 stash@{1} 精准删除 S3，绝不误删新栈顶 S4！
        fs::write(linked_wt_path.join("tracked.txt"), b"stash S4 from wt B\n").expect("write S4");
        let snap_b_save2 = handle_b.refresh_snapshot(None).await.expect("refresh B2");
        let snap_a_drop2 = handle_a.refresh_snapshot(None).await.expect("refresh A2");
        let token_b2 = handle_b.session_token();
        let token_a2 = handle_a.session_token();

        let (b2_entered_tx, b2_entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (a2_started_tx, a2_started_rx) = mpsc::channel::<()>();
        let a2_finished_flag = Arc::new(AtomicBool::new(false));
        let a2_finished_in_hook = Arc::clone(&a2_finished_flag);

        let handle_b_task2 = Arc::clone(&handle_b);
        let save_b2_join = tokio::spawn(async move {
            stash_save_with_hooks(
                &handle_b_task2,
                &token_b2,
                StashSaveRequest {
                    repo_id: snap_b_save2.repo_id,
                    message: Some("S4 from linked worktree B".to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: "op-r5-p004-wt-b-save-s4".to_string(),
                    expected_state_version: snap_b_save2.state_version,
                    expected_index_version: snap_b_save2.index_version,
                },
                None,
                StashSaveTestHooks {
                    before_spawn: Some(Box::new(move || {
                        let _ = b2_entered_tx.send(());
                        let _ = a2_started_rx.recv_timeout(Duration::from_secs(5));
                        std::thread::sleep(Duration::from_millis(120));
                        assert!(
                            !a2_finished_in_hook.load(Ordering::Acquire),
                            "worktree A Drop MUST wait for worktree B Save on shared common_dir"
                        );
                    })),
                    ..Default::default()
                },
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(5), b2_entered_rx)
            .await
            .expect("timeout waiting B entering save critical section")
            .expect("B dropped channel before entering save critical section");
        let handle_a_task2 = Arc::clone(&handle_a);
        let a2_finished_in_task = Arc::clone(&a2_finished_flag);
        let drop_a2_join = tokio::spawn(async move {
            let _ = a2_started_tx.send(());
            let res = stash_drop_for_session(
                &handle_a_task2,
                &token_a2,
                StashDropRequest {
                    repo_id: snap_a_drop2.repo_id,
                    expected_stash_oid: s3,
                    operation_id: "op-r5-p004-wt-a-drop-s3".to_string(),
                    expected_state_version: snap_a_drop2.state_version,
                    expected_index_version: snap_a_drop2.index_version,
                },
                None,
            )
            .await;
            a2_finished_in_task.store(true, Ordering::Release);
            res
        });

        let s4 = save_b2_join
            .await
            .expect("join save B2")
            .expect("save S4 MUST succeed")
            .created_stash_oid
            .expect("S4 oid");
        let drop_a2_resp = drop_a2_join
            .await
            .expect("join drop A2")
            .expect("drop S3 after S4 MUST succeed");
        assert!(drop_a2_resp.stash_dropped);

        let list_final = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: handle_a.repo_id().to_string(),
            },
        )
        .await
        .expect("list final");
        let final_oids: Vec<String> = list_final
            .stashes
            .iter()
            .map(|e| e.stash_oid.clone())
            .collect();
        assert_eq!(
            final_oids,
            vec![s4, s1],
            "S4 MUST remain intact and S3 precisely dropped even under concurrent linked worktree ops"
        );

        d0.assert_decoy_untouched();
    });
}

/// W3A-R4-P0-05：静态空前缀 `url.<base>.insteadOf = ""` 重写必须被拦截，
/// 两个初始 OID 完全相同的独立 bare 仓（目标仓与二次重写落点错误仓）均保持原 OID 零写入。
#[test]
fn r5_p0_05_empty_prefix_insteadof_rewrite_rejected_and_both_same_oid_bares_untouched() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 纯函数断言：绝不跳过 `prefix.is_empty()` 的 insteadOf / pushInsteadOf 规则
        let empty_prefix_rules = vec![UrlRewriteRule {
            base: "/srv/".to_string(),
            prefix: String::new(),
            is_push_only: false,
        }];
        let conflict = find_conflicting_url_rewrite_rule("/srv/repo.git", &empty_prefix_rules);
        assert_eq!(
            conflict.map(|(_, rewritten)| rewritten),
            Some("/srv//srv/repo.git".to_string()),
            "empty-prefix insteadOf rewriting locked URL MUST be detected"
        );

        // 2. 真实双同 OID bare 仓端到端回归
        let fx = DualCloneBareFixture::new("turret-m12-r5-p005-empty-prefix");
        let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p005-d0");

        // 构造 `<srv_prefix>/repo.git`（用户确认的目标仓）与 `<srv_prefix>/<srv_prefix_stripped>/repo.git`（空前缀二次重写后的错误仓）
        let srv_root = d0.active_dir.join("srv");
        let srv_prefix = format!("{}/", srv_root.to_string_lossy().replace('\\', "/"));
        let target_bare = srv_root.join("repo.git");
        let stripped_prefix = srv_prefix.trim_start_matches('/');
        let wrong_bare = srv_root.join(stripped_prefix).join("repo.git");
        fs::create_dir_all(&target_bare).expect("mkdir target bare");
        fs::create_dir_all(&wrong_bare).expect("mkdir wrong bare");
        fx.git_ok_in(&target_bare, &["init", "--bare", "--template=", "-b", "main"]);
        fx.git_ok_in(&wrong_bare, &["init", "--bare", "--template=", "-b", "main"]);
        let target_url = format!("{srv_prefix}repo.git");
        let wrong_url = wrong_bare.to_string_lossy().into_owned();
        fx.git_ok_in(
            &fx.clone_b,
            &["push", &target_url, "refs/heads/main:refs/heads/main"],
        );
        fx.git_ok_in(
            &fx.clone_b,
            &["push", &wrong_url, "refs/heads/main:refs/heads/main"],
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&target_bare, &["rev-parse", "refs/heads/main"]),
            oid_x
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&wrong_bare, &["rev-parse", "refs/heads/main"]),
            oid_x
        );

        // 配置静态 `[remote "origin"] url = repo.git` + `[url "<srv_prefix>"] insteadOf = ""`
        fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", "repo.git"]);
        fx.git_ok_in(
            &fx.clone_a,
            &[
                "config",
                "--local",
                &format!("url.{srv_prefix}.insteadOf"),
                "",
            ],
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.clone_a, &["remote", "get-url", "--push", "origin"]),
            target_url,
            "initial git remote get-url must expand repo.git to <srv_prefix>repo.git"
        );

        // 本地仓改写提交为 Y，尝试向确认地址 target_url 执行安全强推
        fs::write(fx.clone_a.join("app.txt"), b"p005-empty-prefix-payload\n").expect("write");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p005"]);
        let oid_y = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        assert_ne!(oid_y, oid_x);

        let app_state = d0.create_app_state(fx.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open clone A");

        let err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: target_url,
                local_branch: "main".to_string(),
                expected_local_oid: oid_y,
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p005-empty-prefix-reject".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("static empty-prefix insteadOf MUST be rejected before push");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        let reason = err.details.as_ref().expect("details")["reason"]
            .as_str()
            .expect("reason str");
        assert!(
            matches!(
                reason,
                "push_url_subject_to_url_rewrite" | "effective_push_url_rewritten_after_lock"
            ),
            "unexpected rejection reason: {reason}"
        );
        // 严格断言两个同初始 OID 的独立 bare 仓均零改动！
        assert_eq!(
            fx.git_readonly_stdout_in(&wrong_bare, &["rev-parse", "refs/heads/main"]),
            oid_x,
            "wrong rewritten bare repo MUST remain completely untouched at X"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&target_bare, &["rev-parse", "refs/heads/main"]),
            oid_x,
            "target bare repo MUST also remain untouched at X when rejected"
        );

        let _ = handle;
        d0.assert_decoy_untouched();
    });
}

/// W3A-R4-P1-01：已启动写进程在 `Ok(CommandOutput)` 分支发生超时、流排空超时或信号终止时，
/// 必须统一补全 `processSpawned`、`writeOutcomeUncertain`、`autoRetryAllowed=false` 及权威重扫结论。
#[test]
fn r5_p1_01_spawned_write_timeout_stream_drain_and_signal_preserve_uncertainty_across_ops() {
    struct FaultResetGuard(PathBuf);
    impl Drop for FaultResetGuard {
        fn drop(&mut self) {
            set_next_post_spawn_fault_for_test(&self.0, None);
        }
    }

    let assert_uncertain_outcome = |err: &AppError, expected_action: &str, expected_reason: &str| {
        assert!(!err.retryable, "{expected_action} abnormal error MUST NOT be retryable");
        let d = err
            .details
            .as_ref()
            .expect("abnormal spawned output error must carry structured details");
        assert_eq!(d["processSpawned"], true, "{expected_action}: {d:?}");
        assert_eq!(d["writeStarted"], true, "{expected_action}: {d:?}");
        assert_eq!(d["writeOutcomeUncertain"], true, "{expected_action}: {d:?}");
        assert_eq!(d["writeOutcomeStatus"], "outcome_unknown", "{expected_action}: {d:?}");
        assert_eq!(d["autoRetryAllowed"], false, "{expected_action}: {d:?}");
        assert_eq!(d["completedAction"], expected_action, "{expected_action}: {d:?}");
        assert_eq!(d["reason"], expected_reason, "{expected_action}: {d:?}");
        assert_eq!(d["rescanSucceeded"], true, "{expected_action}: {d:?}");
        assert_eq!(d["needsRecovery"], false, "{expected_action}: {d:?}");
    };

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p101-output-faults", true);
        let _guard = FaultResetGuard(repo.path().to_path_buf());
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("tracked.txt", b"c2 payload\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c2"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p101-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let token = handle.session_token();

        // 1. Revert 在提交落盘后返回 `Ok(CommandOutput { timed_out: true })`：
        //    必须返回不确定性 + 权威重扫后的新 HEAD OID（明确反映提交已落盘！）
        let snap_rev = handle.refresh_snapshot(None).await.expect("refresh rev");
        let rp1 = repo.path().to_path_buf();
        let rev_timeout_err = revert_commit_with_hooks(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: snap_rev.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c2_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-r5-p101-revert-timed-out".to_string(),
                expected_state_version: snap_rev.state_version,
            },
            None,
            RevertTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp1,
                        Some(ProcessRunnerPostSpawnFault::TimedOut),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("TimedOut Ok(CommandOutput) during revert MUST fail with uncertainty");
        assert_uncertain_outcome(&rev_timeout_err, "revert_commit", "git_command_timed_out");
        let new_head_on_disk = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        assert_ne!(new_head_on_disk, c2_oid, "revert commit actually landed before timeout");
        assert_eq!(
            rev_timeout_err.details.as_ref().expect("rev d")["rescanHeadOid"],
            new_head_on_disk,
            "authoritative rescanHeadOid MUST report the landed commit OID"
        );

        // 2. Reset 返回信号退出 `Ok(CommandOutput { status_code: None })`
        let snap_rst = handle.latest_snapshot();
        let rp2 = repo.path().to_path_buf();
        let reset_sig_err = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap_rst.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Soft,
                expected_head_oid: new_head_on_disk,
                operation_id: "op-r5-p101-reset-signal".to_string(),
                expected_state_version: snap_rst.state_version,
                expected_index_version: snap_rst.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp2,
                        Some(ProcessRunnerPostSpawnFault::TerminatedBySignal),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("signal exit Ok(CommandOutput) during reset MUST fail with uncertainty");
        assert_uncertain_outcome(
            &reset_sig_err,
            "reset_commit",
            "git_command_terminated_by_signal",
        );

        // 3. Stash Save 返回信号退出 `Ok(CommandOutput { status_code: None })`
        repo.git_ok(&["reset", "--hard", &c2_oid]);
        repo.write_file("tracked.txt", b"save signal payload\n");
        let snap_save = handle.refresh_snapshot(None).await.expect("refresh save");
        let rp3 = repo.path().to_path_buf();
        let save_sig_err = stash_save_with_hooks(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap_save.repo_id.clone(),
                message: Some("R5-P1-01 save signal".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r5-p101-save-signal".to_string(),
                expected_state_version: snap_save.state_version,
                expected_index_version: snap_save.index_version,
            },
            None,
            StashSaveTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp3,
                        Some(ProcessRunnerPostSpawnFault::TerminatedBySignal),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("signal exit during stash save MUST preserve uncertainty");
        assert_uncertain_outcome(
            &save_sig_err,
            "stash_save",
            "git_command_terminated_by_signal",
        );

        // 4. Stash Apply 返回超时 + 5. Stash Drop 返回流排空超时
        let stashes = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_save.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes");
        let stash_oid = stashes
            .stashes
            .first()
            .expect("stash landed before signal")
            .stash_oid
            .clone();

        let snap_apply = handle.refresh_snapshot(None).await.expect("refresh apply");
        let rp4 = repo.path().to_path_buf();
        let apply_to_err = stash_apply_with_hooks(
            &handle,
            &token,
            StashApplyRequest {
                repo_id: snap_apply.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: false,
                operation_id: "op-r5-p101-apply-timeout".to_string(),
                expected_state_version: snap_apply.state_version,
                expected_index_version: snap_apply.index_version,
            },
            None,
            StashApplyPopTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp4,
                        Some(ProcessRunnerPostSpawnFault::TimedOut),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("TimedOut during stash apply MUST preserve uncertainty");
        assert_uncertain_outcome(&apply_to_err, "stash_apply", "git_command_timed_out");
        assert!(apply_to_err.details.as_ref().expect("d")["stashPreserved"].is_boolean());

        let snap_drop = handle.refresh_snapshot(None).await.expect("refresh drop");
        let rp5 = repo.path().to_path_buf();
        let drop_drain_err = stash_drop_with_hooks(
            &handle,
            &token,
            StashDropRequest {
                repo_id: snap_drop.repo_id.clone(),
                expected_stash_oid: stash_oid,
                operation_id: "op-r5-p101-drop-drain".to_string(),
                expected_state_version: snap_drop.state_version,
                expected_index_version: snap_drop.index_version,
            },
            None,
            StashDropTestHooks {
                after_prepare_before_commit: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp5,
                        Some(ProcessRunnerPostSpawnFault::StreamDrainTimedOut),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("StreamDrainTimedOut during stash drop MUST preserve uncertainty");
        assert_uncertain_outcome(
            &drop_drain_err,
            "stash_drop",
            "git_command_stream_drain_timed_out",
        );

        // 6. Revert Continue 流排空超时 & 7. Revert Abort 信号退出
        repo.git_ok(&["reset", "--hard", &c2_oid]);
        repo.write_file("tracked.txt", b"c3 conflict\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c3"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        let snap_c3 = handle.refresh_snapshot(None).await.expect("refresh c3");
        let rev_conf = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap_c3.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c3_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-r5-p101-make-conflict".to_string(),
                expected_state_version: snap_c3.state_version,
            },
        )
        .await
        .expect("create revert conflict");
        assert!(rev_conf.has_conflicts);
        repo.write_file("tracked.txt", b"resolved\n");
        repo.git_ok(&["add", "tracked.txt"]);
        let snap_cont = handle.refresh_snapshot(None).await.expect("refresh cont");
        let rp6 = repo.path().to_path_buf();
        let cont_drain_err = revert_continue_with_hooks(
            &handle,
            &token,
            RevertContinueRequest {
                repo_id: snap_cont.repo_id.clone(),
                operation_id: "op-r5-p101-rev-cont-drain".to_string(),
                expected_state_version: snap_cont.state_version,
                expected_index_version: Some(snap_cont.index_version),
            },
            None,
            RevertTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp6,
                        Some(ProcessRunnerPostSpawnFault::StreamDrainTimedOut),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("StreamDrainTimedOut during revert continue MUST preserve uncertainty");
        assert_uncertain_outcome(
            &cont_drain_err,
            "revert_continue",
            "git_command_stream_drain_timed_out",
        );

        // 重建冲突测 Revert Abort 信号退出
        repo.git_ok(&["reset", "--hard", &c3_oid]);
        let snap_c3_b = handle.refresh_snapshot(None).await.expect("refresh c3 b");
        let rev_conf_b = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap_c3_b.repo_id.clone(),
                target_commit_oid: c2_oid,
                expected_head_oid: c3_oid,
                mainline: None,
                no_commit: false,
                operation_id: "op-r5-p101-make-conflict-abort".to_string(),
                expected_state_version: snap_c3_b.state_version,
            },
        )
        .await
        .expect("create revert conflict for abort");
        assert!(rev_conf_b.has_conflicts);
        let snap_abort = handle.latest_snapshot();
        let rp7 = repo.path().to_path_buf();
        let abort_sig_err = revert_abort_with_hooks(
            &handle,
            &token,
            RevertAbortRequest {
                repo_id: snap_abort.repo_id.clone(),
                operation_id: "op-r5-p101-rev-abort-signal".to_string(),
                expected_state_version: snap_abort.state_version,
                expected_index_version: Some(snap_abort.index_version),
            },
            None,
            RevertTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp7,
                        Some(ProcessRunnerPostSpawnFault::TerminatedBySignal),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("TerminatedBySignal during revert abort MUST preserve uncertainty");
        assert_uncertain_outcome(
            &abort_sig_err,
            "revert_abort",
            "git_command_terminated_by_signal",
        );

        d0.assert_decoy_untouched();
    });
}

/// W3A-R4-P1-02：存在无关未跟踪文件与被忽略文件时，Hard Reset（与 Stash Apply）合法的“已跟踪文件/符号链接→目录”转换
/// 不得再被全树扫描因 `ENOTDIR` 误拒；同时真实未跟踪文件作为祖先时仍必须严格拒绝。
#[test]
fn r5_p1_02_hard_reset_and_stash_apply_file_to_dir_succeed_with_unrelated_untracked_and_ignored() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p102-file-to-dir", true);
        repo.git_ok(&["config", "--local", "core.symlinks", "true"]);
        repo.write_file(".gitignore", b".env\n");
        repo.write_file("node", b"tracked plain file node\n");
        repo.git_ok(&["add", ".gitignore", "node"]);
        repo.git_ok(&["commit", "-m", "feat: c_file node as regular file"]);
        let c_file = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.git_ok(&["rm", "node"]);
        let _ = create_test_file_symlink(Path::new("tracked.txt"), &repo.path().join("node"));
        repo.git_ok(&["add", "node"]);
        repo.git_ok(&["commit", "-m", "feat: c_sym node as symlink"]);
        let c_sym = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.git_ok(&["rm", "node"]);
        repo.write_file("node/sub/inner.txt", b"target directory inner content\n");
        repo.git_ok(&["add", "node/sub/inner.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c_dir node as dir"]);
        let c_dir = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 回到 c_file，并在仓库中写入完全无关的未跟踪文件 `scratch.txt` 与 ignored `.env`
        repo.git_ok(&["reset", "--hard", &c_file]);
        repo.write_file("scratch.txt", b"unrelated untracked scratch\n");
        repo.write_file(".env", b"SECRET_ENV=keep_me\n");

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p102-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap1) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 合法普通文件 `node` -> 目录 `node/sub/inner.txt`（伴随无关 scratch.txt 与 .env）：必须成功！
        let ok_file = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: c_dir.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_file.clone(),
                operation_id: "op-r5-p102-file-to-dir".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("Hard Reset file -> dir with unrelated untracked & ignored files MUST succeed");
        assert_eq!(ok_file.new_head_oid, c_dir);
        assert_eq!(
            repo.read_file("node/sub/inner.txt"),
            b"target directory inner content\n"
        );
        assert_eq!(repo.read_file("scratch.txt"), b"unrelated untracked scratch\n");
        assert_eq!(repo.read_file(".env"), b"SECRET_ENV=keep_me\n");

        // 2. 合法符号链接 `node` -> 目录 `node/sub/inner.txt`（伴随无关 scratch.txt 与 .env）：必须成功！
        repo.git_ok(&["reset", "--hard", &c_sym]);
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh sym");
        let ok_sym = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap2.repo_id.clone(),
                target_commit_oid: c_dir.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_sym,
                operation_id: "op-r5-p102-sym-to-dir".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect("Hard Reset symlink -> dir with unrelated untracked & ignored files MUST succeed");
        assert_eq!(ok_sym.new_head_oid, c_dir);
        assert_eq!(
            repo.read_file("node/sub/inner.txt"),
            b"target directory inner content\n"
        );

        // 3. 反向保护：当 `node` 是真实未跟踪文件（不在 Index）时，Hard Reset 到 `c_dir` 仍必须严格拒绝！
        repo.git_ok(&["rm", "-r", "node"]);
        repo.git_ok(&["commit", "-m", "chore: remove node"]);
        let c_no_node = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("node", b"untracked file named node\n");
        let snap3 = handle.refresh_snapshot(None).await.expect("refresh untracked node");
        let err_untracked = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap3.repo_id.clone(),
                target_commit_oid: c_dir,
                mode: ResetMode::Hard,
                expected_head_oid: c_no_node.clone(),
                operation_id: "op-r5-p102-untracked-node-blocked".to_string(),
                expected_state_version: snap3.state_version,
                expected_index_version: snap3.index_version,
            },
        )
        .await
        .expect_err("Hard Reset MUST still reject untracked non-dir ancestor 'node'");
        assert_eq!(err_untracked.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file("node"), b"untracked file named node\n");
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c_no_node);

        // 4. Stash Apply 在存在无关未跟踪/被忽略文件时，合法将已跟踪文件 `node` 转为目录 `node/sub/inner.txt` 同样成功！
        fs::remove_file(repo.path().join("node")).expect("rm untracked node");
        repo.git_ok(&["reset", "--hard", &c_file]);
        repo.git_ok(&["rm", "node"]);
        repo.write_file("node/sub/inner.txt", b"stash dir inner\n");
        repo.git_ok(&["add", "node/sub/inner.txt"]);
        let snap_st_save = handle.refresh_snapshot(None).await.expect("refresh st save");
        let st_saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_st_save.repo_id.clone(),
                message: Some("R5-P1-02 stash file->dir".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r5-p102-stash-save".to_string(),
                expected_state_version: snap_st_save.state_version,
                expected_index_version: snap_st_save.index_version,
            },
        )
        .await
        .expect("save file->dir stash");
        let st_oid = st_saved.created_stash_oid.expect("st oid");

        let snap_st_apply = handle.latest_snapshot();
        let ok_apply = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_st_apply.repo_id.clone(),
                expected_stash_oid: st_oid,
                restore_index: false,
                operation_id: "op-r5-p102-stash-apply".to_string(),
                expected_state_version: snap_st_apply.state_version,
                expected_index_version: snap_st_apply.index_version,
            },
        )
        .await
        .expect("Stash Apply file -> dir with unrelated untracked & ignored MUST succeed");
        assert!(!ok_apply.has_conflicts);
        assert_eq!(repo.read_file("node/sub/inner.txt"), b"stash dir inner\n");
        assert_eq!(repo.read_file("scratch.txt"), b"unrelated untracked scratch\n");
        assert_eq!(repo.read_file(".env"), b"SECRET_ENV=keep_me\n");

        d0.assert_decoy_untouched();
    });
}

/// W3A-R4-P1-03：干净的 Git LFS（clean/smudge 过滤）工作区可正常执行 Hard Reset，
/// 同时真实修改 LFS 文件内容（含确认后篡改与临写前篡改）必须被拦截保护。
#[test]
fn r5_p1_03_hard_reset_supports_clean_lfs_filter_and_blocks_real_modified_lfs_file() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r5-p103-lfs", true);
        let filter_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p103-lfs-bin");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let clean_bin = filter_dir
            .path()
            .join(if is_windows { "lfs-clean.exe" } else { "lfs-clean" });
        fs::write(&clean_bin, build_cross_platform_test_lfs_clean_binary_bytes())
            .expect("write lfs clean helper");
        platform::set_executable_permissions(&clean_bin).expect("chmod lfs clean helper");
        let clean_cmd_str = clean_bin.to_string_lossy().replace('\\', "/");

        // 配置 Git clean/smudge 过滤（Index 保存 LFS 指针文本，工作区保存实际二进制负载）
        repo.git_ok(&["config", "--local", "filter.testlfs.clean", &clean_cmd_str]);
        repo.git_ok(&["config", "--local", "filter.testlfs.smudge", "cat"]);
        repo.git_ok(&["config", "--local", "filter.testlfs.required", "true"]);

        repo.write_file(".gitattributes", b"*.lfs filter=testlfs\n");
        repo.write_file("README.md", b"readme v1\n");
        let real_lfs_v1 = b"\x89PNG\r\n\x1a\nFAKE_LFS_IMAGE_PAYLOAD_V1_0001";
        repo.write_file("hero.lfs", real_lfs_v1);
        repo.git_ok(&["add", ".gitattributes", "README.md", "hero.lfs"]);
        repo.git_ok(&["commit", "-m", "feat: c1 with clean LFS asset"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 验证 Index 中确实存的是 LFS 指针文本，而工作区存的是实际负载字节（二者字节完全不同！）
        let stored_index_blob = repo.git_stdout(&["show", ":hero.lfs"]);
        assert!(
            stored_index_blob.starts_with("version https://git-lfs.github.com/spec/v1\n"),
            "Index MUST store clean LFS pointer, got: {stored_index_blob:?}"
        );
        assert_eq!(repo.read_file("hero.lfs"), real_lfs_v1);
        assert!(
            repo.git_stdout(&["status", "--porcelain"]).trim().is_empty(),
            "working tree with clean LFS file must be clean"
        );

        // c2：仅修改 README.md，hero.lfs 保持干净
        repo.write_file("README.md", b"readme v2\n");
        repo.git_ok(&["add", "README.md"]);
        repo.git_ok(&["commit", "-m", "docs: c2 update README"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p103-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap_c2) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open LFS repo");
        let token = handle.session_token();

        // 1. 干净 LFS 工作区执行 Hard Reset 回退 README.md 到 c1 -> 必须成功！
        let ok_reset = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_c2.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r5-p103-clean-lfs-hard-reset".to_string(),
                expected_state_version: snap_c2.state_version,
                expected_index_version: snap_c2.index_version,
            },
        )
        .await
        .expect("Hard Reset on clean Git LFS working tree MUST succeed");
        assert_eq!(ok_reset.new_head_oid, c1_oid);
        assert_eq!(repo.read_file("README.md"), b"readme v1\n");

        // 回到 c2 并将工作区 hero.lfs 恢复为真实负载（干净态），再测真实修改 LFS 文件的拦截！
        repo.git_ok(&["reset", "--hard", &c2_oid]);
        repo.write_file("hero.lfs", real_lfs_v1);
        repo.git_ok(&["update-index", "--refresh"]);
        assert!(repo.git_stdout(&["status", "--porcelain"]).trim().is_empty());

        // 2. 确认干净快照后，外部真实修改 hero.lfs 为同长度新字节 -> Hard Reset 必须拦截拒绝并保留修改！
        let snap_clean_2 = handle.refresh_snapshot(None).await.expect("refresh clean 2");
        let modified_same_len = b"\x89PNG\r\n\x1a\nFAKE_LFS_IMAGE_PAYLOAD_V2_9999";
        assert_eq!(modified_same_len.len(), real_lfs_v1.len());
        repo.write_file("hero.lfs", modified_same_len);

        let err_modified = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_clean_2.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r5-p103-modified-lfs-blocked".to_string(),
                expected_state_version: snap_clean_2.state_version,
                expected_index_version: snap_clean_2.index_version,
            },
        )
        .await
        .expect_err("Hard Reset MUST reject really modified LFS file after confirm");
        assert_eq!(err_modified.code, AppErrorCode::StaleState);
        assert_eq!(
            err_modified.details.as_ref().expect("details")["reason"],
            "hard_reset_worktree_changed_after_confirm"
        );
        assert_eq!(repo.read_file("hero.lfs"), modified_same_len);
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

        // 3. 还原干净后，在 before_spawn 晚到篡改 hero.lfs -> 独立冻结的原始字节指纹必须拦截！
        repo.write_file("hero.lfs", real_lfs_v1);
        let snap_clean_3 = handle.refresh_snapshot(None).await.expect("refresh clean 3");
        let rp = repo.path().to_path_buf();
        let err_late = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap_clean_3.repo_id.clone(),
                target_commit_oid: c1_oid,
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r5-p103-late-lfs-blocked".to_string(),
                expected_state_version: snap_clean_3.state_version,
                expected_index_version: snap_clean_3.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(rp.join("hero.lfs"), b"LATE_MODIFIED_LFS_BYTES")
                        .expect("tamper hero.lfs right before spawn");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("before_spawn late modification of LFS file MUST be blocked by raw fingerprint");
        assert_eq!(err_late.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("hero.lfs"), b"LATE_MODIFIED_LFS_BYTES");
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

        d0.assert_decoy_untouched();
    });
}

/// W3A-R4-P1-04：强推地址锁定兼容 Git < 2.46：
/// - 普通仅配 `remote.origin.url`（无既有 `pushurl`）时，不依赖空 `pushurl=` 清空语义，在模拟 Git 2.45 下强推成功；
/// - 当仓库已配置既有 `remote.origin.pushurl` 且模拟 Git 2.45 无法清空返回多地址时，必须在启动 `git push` 前明确拒绝且 0 次调用 push。
#[test]
fn r5_p1_04_force_push_url_lock_compatible_with_pre_2_46_and_rejects_unclearable_pushurl() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = DualCloneBareFixture::new("turret-m12-r5-p104-git245");
        let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        let push_url = fx.origin_push_url(&fx.clone_a);

        let sim_dir = ExclusiveTempDir::new_or_panic("turret-m12-r5-p104-git245-bin");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let sim_exe = sim_dir
            .path()
            .join(if is_windows { "git.exe" } else { "git" });
        let push_log = sim_dir.path().join("push_calls.log");
        let real_git = fx.env_state.resolve_git_program(None);
        fs::write(&sim_exe, build_cross_platform_git_pre_246_sim_binary_bytes())
            .expect("write git245 sim exe");
        platform::set_executable_permissions(&sim_exe).expect("chmod git245 sim exe");
        fs::write(
            sim_dir.path().join("git245_sim.cfg"),
            format!("{real_git}\n{}\n", push_log.display()),
        )
        .expect("write git245_sim.cfg");

        let sim_env = EnvFixState::with_prepended_path_for_test(sim_dir.path().to_path_buf());
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r5-p104-d0");
        let mgr = RepoManager::new_with_data_dir(sim_env, &d0.active_dir);
        mgr.set_git_env_overrides(fx.isolated_git_envs());
        let (handle, _) = mgr
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open repo with git245 sim");

        // 1. 普通远端（仅配置 `remote.origin.url`，无既有 `pushurl`）：不发送空 `pushurl=`，在 Git 2.45 模拟下安全强推成功！
        fs::write(fx.clone_a.join("app.txt"), b"p104-git245-no-pushurl-ok\n").expect("write");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p104 v1"]);
        let oid_v1 = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let _ = fs::write(&push_log, b"");

        let ok_resp = force_push_with_lease(
            &handle,
            ForcePushWithLeaseRequest {
                repo_id: snap1.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_v1.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p104-pre246-compat-ok".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect("force push without pre-existing pushurl MUST succeed on Git < 2.46");
        assert!(!ok_resp.rejected_non_fast_forward);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_v1
        );
        assert_eq!(
            fs::read_to_string(&push_log)
                .unwrap_or_default()
                .lines()
                .count(),
            1
        );

        // 2. 已有 `remote.origin.pushurl` 在模拟 Git 2.45 上空值无法清空返回多地址 -> 启动推送前明确拒绝，push 调用次数严格为 0！
        fx.git_ok_in(
            &fx.clone_a,
            &["remote", "set-url", "--push", "origin", &push_url],
        );
        fs::write(fx.clone_a.join("app.txt"), b"p104-git245-with-pushurl-reject\n").expect("write");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p104 v2"]);
        let oid_v2 = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let _ = fs::write(&push_log, b"");

        let reject_err = force_push_with_lease(
            &handle,
            ForcePushWithLeaseRequest {
                repo_id: snap2.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url,
                local_branch: "main".to_string(),
                expected_local_oid: oid_v2,
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_v1.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p104-pre246-pushurl-reject".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("Git < 2.46 failing to clear existing pushurl MUST be rejected before push");
        assert_eq!(reject_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            reject_err.details.as_ref().expect("details")["reason"],
            "effective_push_url_lock_verification_failed"
        );
        assert_eq!(
            fs::read_to_string(&push_log)
                .unwrap_or_default()
                .lines()
                .count(),
            0,
            "git push MUST NOT be invoked when effective URL lock verification fails"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_v1,
            "remote bare repo MUST remain untouched at oid_v1"
        );

        d0.assert_decoy_untouched();
    });
}
