//! M1.2 Wave 2A 第 10 轮定点收口修复回归测试：
//! - P0-R9-01：隔离完整性核验按平台大小写语义与后覆盖前计算最终生效环境，同步书签探针补齐默认隔离覆盖并核验最终 Command
//! - P1-R9-01：全局统一 `session -> state` 锁序，双屏障 + 有界超时并发验证预览登记/关仓重开与带会话令牌写操作零死锁
//! - P1-R9-02：共享空 Hook 目录与 D0 安全 Hook 路径在相对临时目录基准下统一返回绝对规范路径，异目录执行 Git 绝不误命中相对 Hook
//! - P1-R9-03：Clone / Init 隔离预检提前到创建目录前，副作用后命令构造或启动失败绝不绕过既有清理与终帧流程
//!
//! 严守 D0 测试隔离红线：全部使用独立临时目录、受控隔离 Git 配置与原生跨平台 Git spy，零新增平台 `#[cfg]`。

use super::*;
use crate::git::cli_writer::clone_repo::clone_repo_internal;
use crate::git::cli_writer::clone_staging::CloneInternalOptions;
use crate::git::cli_writer::init::{init_repo_internal, InitInternalOptions};
use crate::git::cli_writer::write_support::{
    path_for_git_env, path_for_git_env_for_target, resolve_d0_safe_hooks_path,
};
use crate::ipc::{
    AppErrorCode, BookmarkMutationRequest, CloneCleanupStatus, ClonePhase, CloneRepoRequest,
    CloneStreamFrame, CloneTerminalKind, InitRepoRequest, PrepareDiscardFilesRequest, SyncAuthMode,
};
use crate::platform::{ExclusiveTempDir, PlatformTarget, VerifiedEmptyHooksCache};
use crate::repo_manager::{RepoManager, WriteOpRequest};
use serde::Deserialize;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Barrier, Mutex as StdMutex};
use std::time::Duration;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct R10GitSpyRecord {
    argv: Vec<String>,
    home: String,
    userprofile: String,
    xdg: String,
    global: String,
    system: String,
    nosystem: String,
}

/// 构造跨平台原生编译 Git spy 目录与日志路径（复用 `build_cross_platform_git_spy_binary_bytes`）
fn setup_native_git_spy(
    real_git: &str,
    prefix: &str,
) -> (ExclusiveTempDir, PathBuf, PathBuf, PathBuf) {
    let spy_root = ExclusiveTempDir::new_or_panic(prefix);
    let spy_bin_dir = spy_root.path().join("bin");
    fs::create_dir_all(&spy_bin_dir).expect("mkdir spy bin dir");
    let spy_log_path = spy_root.path().join("git-spy.jsonl");
    fs::write(&spy_log_path, b"").expect("init spy log");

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
    (spy_root, spy_bin_dir, spy_exe, spy_log_path)
}

fn read_git_spy_records(log_path: &Path) -> Vec<R10GitSpyRecord> {
    fs::read_to_string(log_path)
        .expect("read spy log")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<R10GitSpyRecord>(line)
                .unwrap_or_else(|err| panic!("解析 Git spy JSONL 失败: {err}, line={line}"))
        })
        .collect()
}

/// 将绝对路径转换为相对于给定基准目录的相对路径（纯词法计算，不触碰仓库工作区也不修改全局 cwd）
fn compute_relative_path(from_dir: &Path, to_path: &Path) -> Option<PathBuf> {
    let from_comps: Vec<Component<'_>> = from_dir.components().collect();
    let to_comps: Vec<Component<'_>> = to_path.components().collect();
    // 若在 Windows 上处于不同盘符前缀则无法构造相对路径
    if from_comps.first() != to_comps.first() {
        return None;
    }
    let mut common = 0usize;
    while common < from_comps.len()
        && common < to_comps.len()
        && from_comps[common] == to_comps[common]
    {
        common += 1;
    }
    let mut rel = PathBuf::new();
    for comp in &from_comps[common..] {
        if matches!(comp, Component::Normal(_)) {
            rel.push("..");
        }
    }
    for comp in &to_comps[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        rel.push(".");
    }
    Some(rel)
}

/// P0-R9-01：隔离完整性核验必须按当前平台键名大小写规则与“后覆盖前”最终生效集合计算；
/// 同步书签探针 `mutate_bookmarks(AddBookmark)` 在 `set_git_env_overrides` 仅设置部分覆盖时仍完整注入默认隔离环境，
/// 而在必需键被覆盖为空时 fail-closed 拒绝且不启动任何 Git 子进程；普通生产实例与完整隔离实例不受误拒。
#[test]
fn m12_r10_p0_01_isolation_env_case_duplicate_partial_and_sync_bookmark_probe() {
    let full_upper: Vec<(OsString, OsString)> = vec![
        (OsString::from("HOME"), OsString::from("/iso/home")),
        (OsString::from("USERPROFILE"), OsString::from("/iso/home")),
        (OsString::from("XDG_CONFIG_HOME"), OsString::from("/iso/xdg")),
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            OsString::from("/iso/global.gitconfig"),
        ),
        (
            OsString::from("GIT_CONFIG_SYSTEM"),
            OsString::from("/iso/system.gitconfig"),
        ),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
    ];

    // 1. 平台键名大小写语义纯逻辑矩阵
    let full_lower: Vec<(OsString, OsString)> = vec![
        (OsString::from("home"), OsString::from("/iso/home")),
        (OsString::from("userprofile"), OsString::from("/iso/home")),
        (OsString::from("xdg_config_home"), OsString::from("/iso/xdg")),
        (
            OsString::from("git_config_global"),
            OsString::from("/iso/global.gitconfig"),
        ),
        (
            OsString::from("git_config_system"),
            OsString::from("/iso/system.gitconfig"),
        ),
        (OsString::from("git_config_nosystem"), OsString::from("1")),
    ];

    assert!(EnvFixState::has_complete_git_isolation_envs_for_target(
        PlatformTarget::MacOs,
        &full_upper
    ));
    assert!(EnvFixState::has_complete_git_isolation_envs_for_target(
        PlatformTarget::Linux,
        &full_upper
    ));
    assert!(EnvFixState::has_complete_git_isolation_envs_for_target(
        PlatformTarget::Windows,
        &full_upper
    ));

    assert!(
        !EnvFixState::has_complete_git_isolation_envs_for_target(
            PlatformTarget::MacOs,
            &full_lower
        ),
        "macOS 必须严格区分大小写，拒绝小写 home/git_config_global"
    );
    assert!(
        !EnvFixState::has_complete_git_isolation_envs_for_target(
            PlatformTarget::Linux,
            &full_lower
        ),
        "Linux 必须严格区分大小写，拒绝小写 home/git_config_global"
    );
    assert!(
        EnvFixState::has_complete_git_isolation_envs_for_target(
            PlatformTarget::Windows,
            &full_lower
        ),
        "Windows 环境变量大小写不敏感，合法小写非空键应放行"
    );

    // 2. 重复键后覆盖前语义（先合法后置空必须拒绝，先空后合法应放行）
    let mut cleared_later = full_upper.clone();
    cleared_later.push((OsString::from("HOME"), OsString::from("")));
    for target in [
        PlatformTarget::MacOs,
        PlatformTarget::Linux,
        PlatformTarget::Windows,
    ] {
        assert!(
            !EnvFixState::has_complete_git_isolation_envs_for_target(target, &cleared_later),
            "先有合法 HOME 后被置空在 {target:?} 上必须判定不完整"
        );
    }

    let mut repaired_later = vec![(OsString::from("HOME"), OsString::from(""))];
    repaired_later.extend(full_upper.clone());
    for target in [
        PlatformTarget::MacOs,
        PlatformTarget::Linux,
        PlatformTarget::Windows,
    ] {
        assert!(
            EnvFixState::has_complete_git_isolation_envs_for_target(target, &repaired_later),
            "先空后合法覆盖在 {target:?} 上最终值非空，应判定完整"
        );
    }

    // 大小写交叉覆盖：小写 home 置空在 Windows 覆盖大写 HOME（不完整），在 macOS/Linux 不影响大写 HOME（仍完整）
    let mut lower_clear_after_upper = full_upper.clone();
    lower_clear_after_upper.push((OsString::from("home"), OsString::from("")));
    assert!(
        !EnvFixState::has_complete_git_isolation_envs_for_target(
            PlatformTarget::Windows,
            &lower_clear_after_upper
        ),
        "Windows 下后续小写 home='' 覆盖先前大写 HOME，必须判定不完整"
    );
    assert!(
        EnvFixState::has_complete_git_isolation_envs_for_target(
            PlatformTarget::MacOs,
            &lower_clear_after_upper
        ),
        "macOS 下独立小写 home='' 不覆盖大写 HOME，大写 HOME 仍有效"
    );

    // 3. 在 Unix 宿主上验证 configure_isolation(小写键) 与 with_env_and_data_dir 均拒绝放行
    if platform::current_platform() != PlatformTarget::Windows {
        let lower_env = EnvFixState::new();
        lower_env.configure_isolation(full_lower.clone());
        assert!(
            lower_env.ensure_git_isolation_ready(&[]).is_err(),
            "Unix 宿主上仅配置小写隔离键时 ensure_git_isolation_ready 必须 fail-closed 拒绝"
        );

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r10-p0-01-lower-data");
        let mgr = RepoManager::with_env_and_data_dir_with_iso_factory_for_test(
            lower_env,
            data_dir.path(),
            |_prefix| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "lower-case env should not bypass default iso creation",
                ))
            },
        );
        assert!(
            mgr.env_state().isolation_init_error().is_some(),
            "Unix 上仅有小写隔离键时不得视作已有完整隔离覆盖跳过默认目录创建"
        );
    }

    // 4. ensure_git_isolation_ready_for_command 严格核验 Command 自身环境变量（不借默认覆盖伪放行）
    let iso_env = EnvFixState::new();
    iso_env.configure_isolation(full_upper.clone());
    let bare_cmd = std::process::Command::new("git");
    assert!(
        iso_env
            .ensure_git_isolation_ready_for_command(&bare_cmd)
            .is_err(),
        "未向 Command 自身注入隔离变量时，ensure_git_isolation_ready_for_command 绝不得借默认覆盖放行"
    );
    let mut cleared_cmd = std::process::Command::new("git");
    for (k, v) in &full_upper {
        cleared_cmd.env(k, v);
    }
    cleared_cmd.env("GIT_CONFIG_GLOBAL", "");
    assert!(
        iso_env
            .ensure_git_isolation_ready_for_command(&cleared_cmd)
            .is_err(),
        "Command 上 GIT_CONFIG_GLOBAL 被置空时必须 fail-closed 拒绝"
    );

    // 5. 同步书签探针 mutate_bookmarks(AddBookmark) 实际子进程环境完整性验证（跨平台原生 Git spy）
    let repo = TempGitRepo::new("turret-m12-r10-p0-01-bookmark-repo", true);
    repo.write_file("seed_bm.txt", b"hello\n");
    repo.git_ok(&["add", "seed_bm.txt"]);
    repo.git_ok(&["commit", "-m", "feat: seed r10 bookmark isolation test"]);

    let real_git = repo.env_state.resolve_git_program(None);
    let (_spy_root, spy_bin_dir, _spy_exe, spy_log_path) =
        setup_native_git_spy(&real_git, "turret-m12-r10-p0-01-spy");

    let bm_data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r10-p0-01-bm-data");
    let spy_env = EnvFixState::with_prepended_path_for_test(spy_bin_dir);
    let manager = RepoManager::with_env_and_data_dir(spy_env, bm_data_dir.path());

    // 记录默认隔离环境变量的期望值
    let default_envs = manager.env_state().default_git_env_overrides();
    let find_default = |key: &str| -> String {
        default_envs
            .iter()
            .rev()
            .find(|(k, _)| k == OsStr::new(key))
            .map(|(_, v)| v.to_string_lossy().into_owned())
            .unwrap_or_else(|| panic!("默认隔离环境缺少 {key}"))
    };
    let expected_home = find_default("HOME");
    let expected_userprofile = find_default("USERPROFILE");
    let expected_xdg = find_default("XDG_CONFIG_HOME");
    let expected_global = find_default("GIT_CONFIG_GLOBAL");
    let expected_system = find_default("GIT_CONFIG_SYSTEM");
    let expected_nosystem = find_default("GIT_CONFIG_NOSYSTEM");

    // 关键复现步骤：通过 set_git_env_overrides 仅设置部分覆盖（不含 HOME / GIT_CONFIG_GLOBAL 等）
    manager.set_git_env_overrides(vec![(
        OsString::from("GIT_AUTHOR_NAME"),
        OsString::from("PartialOverrideOnly"),
    )]);

    fs::write(&spy_log_path, b"").expect("clear spy log before mutate_bookmarks");
    let snapshot = manager
        .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
            name: "r10-partial-override-repo".to_string(),
            worktree_path: repo.path().to_string_lossy().into_owned(),
            folder_id: None,
        })
        .expect("部分覆盖下同步 mutate_bookmarks(AddBookmark) 必须补齐默认隔离环境并成功");
    assert_eq!(snapshot.bookmarks.len(), 1);

    let records = read_git_spy_records(&spy_log_path);
    assert!(
        records
            .iter()
            .any(|rec| rec.argv.iter().any(|arg| arg == "rev-parse")),
        "必须观察到同步 mutate_bookmarks 实际执行的 git rev-parse 子进程，实际={records:?}"
    );
    for rec in &records {
        assert_eq!(
            rec.home, expected_home,
            "同步书签 Git 子进程 HOME 必须来自隔离环境而非宿主，argv={:?}",
            rec.argv
        );
        assert_eq!(
            rec.userprofile, expected_userprofile,
            "同步书签 Git 子进程 USERPROFILE 必须来自隔离环境，argv={:?}",
            rec.argv
        );
        assert_eq!(
            rec.xdg, expected_xdg,
            "同步书签 Git 子进程 XDG_CONFIG_HOME 必须来自隔离环境，argv={:?}",
            rec.argv
        );
        assert_eq!(
            rec.global, expected_global,
            "同步书签 Git 子进程 GIT_CONFIG_GLOBAL 必须来自隔离环境，argv={:?}",
            rec.argv
        );
        assert_eq!(
            rec.system, expected_system,
            "同步书签 Git 子进程 GIT_CONFIG_SYSTEM 必须来自隔离环境，argv={:?}",
            rec.argv
        );
        assert_eq!(
            rec.nosystem, expected_nosystem,
            "同步书签 Git 子进程 GIT_CONFIG_NOSYSTEM 必须为 1，argv={:?}",
            rec.argv
        );
    }

    // 反向场景：若 set_git_env_overrides 将 HOME 覆写为空串，同步书签探针必须 fail-closed 拒绝且零启动 Git
    manager.set_git_env_overrides(vec![(OsString::from("HOME"), OsString::from(""))]);
    fs::write(&spy_log_path, b"").expect("clear spy log before empty HOME override");
    let err = manager
        .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
            name: "r10-empty-home-rejected".to_string(),
            worktree_path: repo.path().to_string_lossy().into_owned(),
            folder_id: None,
        })
        .expect_err("HOME 被覆盖为空时同步 mutate_bookmarks 必须 fail-closed 拒绝");
    assert_eq!(err.code, AppErrorCode::IoError);
    assert!(
        read_git_spy_records(&spy_log_path).is_empty(),
        "隔离完整性核验失败后绝不得启动同步 Git 子进程"
    );

    // 6. 回归保护：非隔离生产实例与完整 TURRET_ISOLATED_DATA_DIR 配置均不受误拒
    let regular_env = EnvFixState::new();
    assert!(!regular_env.is_d0_isolated());
    assert!(regular_env.ensure_git_isolation_ready(&[]).is_ok());
    assert!(regular_env
        .ensure_git_isolation_ready_for_command(&bare_cmd)
        .is_ok());

    let iso_root = ExclusiveTempDir::new_or_panic("turret-m12-r10-p0-01-full-iso");
    let iso_cfg = crate::desktop::prepare_isolated_runtime_from_value(Some(
        iso_root.path().as_os_str(),
    ))
    .expect("prepare isolated runtime")
    .expect("isolated runtime config");
    assert!(
        EnvFixState::has_complete_git_isolation_envs(&iso_cfg.git_env_overrides()),
        "完整 TURRET_ISOLATED_DATA_DIR 生成的隔离覆盖必须通过完整性核验"
    );
}

/// P1-R9-01：双屏障 + 5 秒有界超时并发回归测试 —— 同仓并发执行 Discard 预览登记 / 关仓重开 与 带会话令牌写操作，
/// 验证全局统一 `session -> state` 锁序绝不发生死锁。
#[test]
fn m12_r10_p1_01_session_state_lock_order_no_deadlock_under_barrier_concurrency() {
    let rt = build_test_rt();
    let repo = TempGitRepo::new("turret-m12-r10-p1-01-lock-order", true);
    repo.write_file("a.txt", b"base-a\n");
    repo.git_ok(&["add", "a.txt"]);
    repo.git_ok(&["commit", "-m", "feat: seed lock order test"]);
    repo.write_file("a.txt", b"dirty-a\n");

    let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-01-data");
    let manager = Arc::new(repo.new_isolated_manager(data_dir.path()));
    let (handle, snap0) = rt
        .block_on(manager.open_repo_handle(repo.path(), None))
        .expect("open repo");

    // 场景 A：50 轮双屏障同步起跑，线程 1 并发执行 register_prepared_worktree_targets（session -> state），
    //        线程 2 并发执行带 session_token 的写操作（经 handle_write_core 第 4 步临界区），5 秒超时即判定死锁失败。
    let (done_tx, done_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let handle_a = Arc::clone(&handle);
    let mgr_a = Arc::clone(&manager);
    let repo_path_a = repo.path().to_path_buf();
    let repo_id_a = snap0.repo_id.clone();

    let driver = std::thread::spawn(move || {
        const ROUNDS: usize = 50;
        let start_barrier = Arc::new(Barrier::new(2));
        let end_barrier = Arc::new(Barrier::new(2));

        let sb1 = Arc::clone(&start_barrier);
        let eb1 = Arc::clone(&end_barrier);
        let h1 = Arc::clone(&handle_a);
        let m1 = Arc::clone(&mgr_a);
        let p1 = repo_path_a.clone();
        let rid1 = repo_id_a.clone();

        let t1 = std::thread::spawn(move || {
            let local_rt = build_test_rt();
            for round in 0..ROUNDS {
                sb1.wait();
                if round % 5 == 4 {
                    // 周期性穿插关仓与重开（mark_session_closed / reopen_session）
                    let _ = m1.close_repo(&rid1);
                    let _ = local_rt.block_on(m1.open_repo_handle(&p1, None));
                } else {
                    let cur_gen = h1.session_generation();
                    let (sv, iv) = h1.current_versions();
                    let _ = h1.register_prepared_worktree_targets(cur_gen, sv, iv, HashMap::new());
                }
                eb1.wait();
            }
        });

        let sb2 = Arc::clone(&start_barrier);
        let eb2 = Arc::clone(&end_barrier);
        let h2 = Arc::clone(&handle_a);
        let t2 = std::thread::spawn(move || {
            let local_rt = build_test_rt();
            for round in 0..ROUNDS {
                sb2.wait();
                let tok = h2.session_token();
                let (sv, iv) = h2.current_versions();
                let req = WriteOpRequest::new(format!("op-r10-lock-order-{round}"))
                    .with_expected_versions(Some(sv), Some(iv));
                let _ = local_rt.block_on(h2.execute_write_for_session_with_post_publish(
                    req,
                    &tok,
                    None,
                    |_ctx| async { Ok::<(), AppError>(()) },
                    |(), snap, _| async move { Ok(((), snap)) },
                ));
                eb2.wait();
            }
        });

        let res1 = t1.join();
        let res2 = t2.join();
        let outcome = match (res1, res2) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(_), _) => Err("预览登记/关仓重开并发线程 panic".to_string()),
            (_, Err(_)) => Err("带会话令牌写操作并发线程 panic".to_string()),
        };
        let _ = done_tx.send(outcome);
    });

    match done_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => {
            driver.join().expect("join concurrency driver");
        }
        Ok(Err(msg)) => panic!("锁序并发回归测试线程异常: {msg}"),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("P1-R9-01 回归失败：预览登记/关仓重开与带会话令牌写操作并发在 5 秒内发生死锁超时！");
        }
        Err(err) => panic!("锁序并发测试通道异常关闭: {err}"),
    }

    // 并发结束后，正常重新打开/预览链路仍保持健康可用
    let (live_handle, live_snap) = rt
        .block_on(manager.open_repo_handle(repo.path(), None))
        .expect("并发结束后重新打开仓库必须成功");
    let prep = rt
        .block_on(prepare_discard_files(
            &live_handle,
            PrepareDiscardFilesRequest {
                repo_id: live_snap.repo_id,
                paths: vec!["a.txt".to_string()],
            },
            None,
        ))
        .expect("并发结束后正式 prepare_discard_files 必须正常签发新凭据");
    assert!(!prep.expected_targets[0].preparation_token.is_empty());
}

/// P1-R9-02：在相对临时目录基准与异目录仓库（cwd A 启动、仓库在目录 B）场景下，
/// `VerifiedEmptyHooksCache`（与 `ensure_verified_empty_hooks_dir` 同源）首次创建与复用均返回绝对规范路径；
/// `resolve_d0_safe_hooks_path` 传入相对 `common_dir` 时同样返回绝对规范路径；
/// 真实在仓库 B 执行 Git 命令不会误命中目录 B 下同名相对路径中的恶意 Hook（先做正向对照证明相对路径会误命中）。
#[test]
fn m12_r10_p1_02_empty_hooks_dir_returns_canonical_absolute_path_under_relative_tmpdir() {
    // 1. Windows 扩展前缀路径格式兼容性纯逻辑验证
    assert_eq!(
        path_for_git_env_for_target(
            PlatformTarget::Windows,
            Path::new(r"\\?\C:\Users\dev\AppData\Local\Temp\turret-empty-hooks-1")
        ),
        OsString::from(r"C:\Users\dev\AppData\Local\Temp\turret-empty-hooks-1"),
        "Windows 规范绝对路径应剥离 \\\\?\\ 盘符前缀以兼容 Git"
    );
    assert_eq!(
        path_for_git_env_for_target(
            PlatformTarget::Windows,
            Path::new(r"\\?\UNC\server\share\turret-empty-hooks-1")
        ),
        OsString::from(r"\\server\share\turret-empty-hooks-1"),
        "Windows UNC 规范路径应转换为 \\\\server\\share 格式"
    );

    // 2. 在当前进程工作目录基准下，基于独立临时目录 A 构造相对临时目录路径（零修改全局 cwd/TMPDIR，零污染仓库工作区）
    let cwd_a = fs::canonicalize(std::env::current_dir().expect("read current_dir"))
        .expect("canonicalize current_dir");
    let dir_a = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-02-dir-a");
    let rel_tmp_abs = fs::canonicalize(dir_a.path())
        .expect("canonicalize dir_a")
        .join("rel-tmp");
    fs::create_dir_all(&rel_tmp_abs).expect("mkdir dir_a/rel-tmp");

    let Some(rel_base_from_cwd) = compute_relative_path(&cwd_a, &rel_tmp_abs) else {
        eprintln!("[M12-ENV-UNSUPPORTED] 当前工作目录与系统临时目录位于不同盘符，跳过相对路径构造");
        return;
    };
    assert!(
        !rel_base_from_cwd.is_absolute(),
        "测试构造的临时基准路径必须为相对路径: {}",
        rel_base_from_cwd.display()
    );

    // 首次创建与二次复用必须统一返回绝对规范路径
    let cache = VerifiedEmptyHooksCache::new();
    let first_path = cache
        .ensure_in(&rel_base_from_cwd)
        .expect("首次在相对临时目录下创建隔离空 Hook 目录必须成功");
    assert!(
        first_path.is_absolute(),
        "首次创建返回的空 Hook 路径必须为绝对路径，实际={}",
        first_path.display()
    );
    let expected_canon = fs::canonicalize(&first_path).expect("canonicalize first_path");
    assert_eq!(
        first_path, expected_canon,
        "首次创建返回的空 Hook 路径必须已是规范路径"
    );

    let reused_path = cache
        .ensure_in(&rel_base_from_cwd)
        .expect("复用校验隔离空 Hook 目录必须成功");
    assert!(
        reused_path.is_absolute(),
        "复用返回的空 Hook 路径必须为绝对路径，实际={}",
        reused_path.display()
    );
    assert_eq!(
        reused_path, first_path,
        "复用返回必须与首次创建的规范绝对路径完全一致"
    );

    // 同步验证全局 ensure_verified_empty_hooks_dir() 同样返回绝对规范路径
    let global_hooks_dir = platform::ensure_verified_empty_hooks_dir()
        .expect("global ensure_verified_empty_hooks_dir must succeed");
    assert!(
        global_hooks_dir.is_absolute(),
        "全局 ensure_verified_empty_hooks_dir 必须返回绝对路径"
    );

    // 3. 在独立目录 B 构造真实仓库，验证 resolve_d0_safe_hooks_path 传入相对 common_dir 也返回绝对规范路径
    let repo_b = TempGitRepo::new("turret-m12-r10-p1-02-repo-b", true);
    repo_b.write_file("seed.txt", b"seed\n");
    repo_b.git_ok(&["add", "seed.txt"]);
    repo_b.git_ok(&["commit", "-m", "feat: seed repo B for relative hooksPath test"]);

    let repo_b_canon_git =
        fs::canonicalize(repo_b.path().join(".git")).expect("canonicalize repo_b/.git");
    if let Some(rel_common_dir) = compute_relative_path(&cwd_a, &repo_b_canon_git) {
        assert!(!rel_common_dir.is_absolute());
        let resolved_default = resolve_d0_safe_hooks_path(&rel_common_dir)
            .expect("resolve_d0_safe_hooks_path with relative common_dir");
        let resolved_default_path = PathBuf::from(&resolved_default);
        assert!(
            resolved_default_path.is_absolute(),
            "传入相对 common_dir 时 resolve_d0_safe_hooks_path 必须返回绝对规范路径，实际={}",
            resolved_default_path.display()
        );
    }

    // 4. 在 POSIX 下做真实 Git 执行对照：仓库 B 下植入同名相对路径 `rel-tmp/<leaf>/post-index-change`
    if platform::current_platform() == PlatformTarget::Windows {
        eprintln!("[M12-ENV-UNSUPPORTED] POSIX shell Hook 相对路径误命中对照仅在 POSIX 运行");
        return;
    }

    let hooks_leaf = first_path
        .file_name()
        .expect("hooks dir leaf name")
        .to_os_string();
    let simulated_relative_hooks = PathBuf::from("rel-tmp").join(&hooks_leaf);
    let b_trap_hooks_dir = repo_b.path().join(&simulated_relative_hooks);
    fs::create_dir_all(&b_trap_hooks_dir).expect("mkdir repo_b relative trap hooks dir");

    let marker_dir = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-02-marker");
    let b_hook_marker = marker_dir.path().join("repo-b-relative-hook-fired.marker");
    let b_trap_script = b_trap_hooks_dir.join("post-index-change");
    fs::write(
        &b_trap_script,
        format!(
            "#!/bin/sh\necho 'b-relative-trap' >> '{}'\nexit 0\n",
            b_hook_marker.display()
        ),
    )
    .expect("write repo_b trap hook");
    platform::set_executable_permissions(&b_trap_script).expect("chmod repo_b trap hook");

    // 4a. 正向对照：若向在仓库 B 执行的 Git 传入未规范化的相对路径，则会误命中仓库 B 下的恶意 Hook！
    repo_b.write_file("probe_rel.txt", b"relative-path-check\n");
    let rel_hooks_cfg = format!("core.hooksPath={}", simulated_relative_hooks.display());
    repo_b.git_ok(&["-c", &rel_hooks_cfg, "add", "probe_rel.txt"]);
    assert!(
        b_hook_marker.exists(),
        "正向对照失败：相对 core.hooksPath 在仓库 B 下执行 Git 必须真实命中仓库 B 内的相对 Hook"
    );
    fs::remove_file(&b_hook_marker).expect("clear positive control marker");

    // 4b. 安全路径验证：使用经核验返回的绝对规范路径（经 path_for_git_env 转换）在仓库 B 执行真实 Git，绝不命中目录 B 的 Hook
    repo_b.write_file("probe_abs.txt", b"canonical-abs-path-check\n");
    let safe_hooks_os = path_for_git_env(&reused_path);
    let safe_hooks_cfg = format!("core.hooksPath={}", safe_hooks_os.to_string_lossy());
    repo_b.git_ok(&["-c", &safe_hooks_cfg, "add", "probe_abs.txt"]);
    assert!(
        !b_hook_marker.exists(),
        "使用绝对规范空 Hook 路径在仓库 B 执行 Git 绝不得误命中目录 B 下的相对路径 Hook！"
    );
}

/// P1-R9-03：Clone / Init 在隔离预检或命令构造失败时绝不遗留临时暂存目录或新建空目录，
/// 且 Clone 在已发 Preparing 进度并创建暂存目录后失败时必须进入 NotStarted 清理并发出终帧，
/// Init 必须严格保护原先已存在目录绝不误删。
#[test]
fn m12_r10_p1_03_clone_and_init_cleanup_on_isolation_preflight_or_command_build_failure() {
    let rt = build_test_rt();
    rt.block_on(async {
        let src_repo = TempGitRepo::new("turret-m12-r10-p1-03-src", true);
        src_repo.write_file("file.txt", b"hello\n");
        src_repo.git_ok(&["add", "file.txt"]);
        src_repo.git_ok(&["commit", "-m", "feat: seed r10 clone/init cleanup test"]);

        let has_clone_tmp_entries = |parent: &Path| -> bool {
            fs::read_dir(parent)
                .expect("read parent dir")
                .filter_map(Result::ok)
                .any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(".turret-clone-tmp-")
                })
        };

        // 1. Clone 前置预检：隔离初始化一开始就已失败 -> 在创建暂存目录和发 Preparing 之前直接拒绝，零临时目录残留
        let clone_parent_1 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-clone-pre");
        let failing_data_1 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-data-1");
        let failing_mgr = RepoManager::with_env_and_data_dir_with_iso_factory_for_test(
            EnvFixState::new(),
            failing_data_1.path(),
            |_prefix| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected isolation failure before clone",
                ))
            },
        );
        let frames_1: Arc<StdMutex<Vec<CloneStreamFrame>>> = Arc::new(StdMutex::new(Vec::new()));
        let frames_1_cb = Arc::clone(&frames_1);
        let preflight_err = clone_repo_internal(
            &failing_mgr,
            CloneRepoRequest {
                operation_id: "op-r10-clone-preflight-fail".to_string(),
                remote_url: src_repo.path().to_string_lossy().into_owned(),
                target_path: clone_parent_1
                    .path()
                    .join("target-1")
                    .to_string_lossy()
                    .into_owned(),
                branch: None,
                auth_mode: SyncAuthMode::NonInteractive,
            },
            move |frame| {
                frames_1_cb.lock().expect("lock frames_1").push(frame);
            },
            CloneInternalOptions::default(),
        )
        .await
        .expect_err("隔离初始化已失败时 Clone 前置预检必须直接拒绝");
        assert_eq!(preflight_err.code, AppErrorCode::IoError);
        assert!(
            !has_clone_tmp_entries(clone_parent_1.path()),
            "Clone 前置隔离预检失败后父目录绝不得遗留 .turret-clone-tmp-* 暂存目录"
        );
        assert!(
            frames_1.lock().expect("lock frames_1").is_empty(),
            "Clone 前置预检失败尚未开始准备阶段，不应发出悬空 Preparing 帧"
        );

        // 2. Clone 已创建暂存目录并发送 Preparing 后，build_clone_git_command 隔离复核失败 ->
        //    必须进入 NotStarted 清理、删除暂存目录并发送 CleaningUp 与 Failed 终帧
        let clone_parent_2 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-clone-post");
        let clone_data_2 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-data-2");
        let ok_mgr = src_repo.new_isolated_manager(clone_data_2.path());
        let env_for_hook = ok_mgr.env_state().clone();
        let observed_staging = Arc::new(StdMutex::new(None::<PathBuf>));
        let observed_staging_cb = Arc::clone(&observed_staging);
        let frames_2: Arc<StdMutex<Vec<CloneStreamFrame>>> = Arc::new(StdMutex::new(Vec::new()));
        let frames_2_cb = Arc::clone(&frames_2);
        let frames_2_check = Arc::clone(&frames_2);

        let clone_resp = clone_repo_internal(
            &ok_mgr,
            CloneRepoRequest {
                operation_id: "op-r10-clone-build-cmd-fail".to_string(),
                remote_url: src_repo.path().to_string_lossy().into_owned(),
                target_path: clone_parent_2
                    .path()
                    .join("target-2")
                    .to_string_lossy()
                    .into_owned(),
                branch: None,
                auth_mode: SyncAuthMode::NonInteractive,
            },
            move |frame| {
                frames_2_cb.lock().expect("lock frames_2").push(frame);
            },
            CloneInternalOptions {
                after_staging_before_build_cmd_hook: Some(Box::new(move |staging_dir| {
                    assert!(
                        staging_dir.is_dir(),
                        "触发命令构造失败钩子时暂存目录必须已创建"
                    );
                    assert!(
                        frames_2_check
                            .lock()
                            .expect("lock frames_2_check")
                            .iter()
                            .any(|f| matches!(
                                f,
                                CloneStreamFrame::Progress {
                                    phase: ClonePhase::Preparing,
                                    ..
                                }
                            )),
                        "触发命令构造失败钩子前必须已发出 Preparing 进度帧"
                    );
                    *observed_staging_cb.lock().expect("lock observed_staging") =
                        Some(staging_dir.to_path_buf());
                    // 注入隔离失败，使随后的 build_clone_git_command 返回 Err
                    env_for_hook.mark_isolation_init_failed("injected post-staging isolation fail");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("已发 Preparing 且创建暂存目录后命令构造失败应走正常 Failed 终态响应而非绕过清理返回 Err");

        assert_eq!(clone_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(
            clone_resp.cleanup_status,
            CloneCleanupStatus::Cleaned,
            "命令构造失败后必须经 NotStarted 分支安全清理暂存目录"
        );
        assert!(clone_resp.retained_temp_path.is_none());
        let created_staging = observed_staging
            .lock()
            .expect("lock observed_staging")
            .clone()
            .expect("应捕获已创建的暂存目录路径");
        assert!(
            !created_staging.exists() && !has_clone_tmp_entries(clone_parent_2.path()),
            "Clone 命令构造失败后暂存目录 '{}' 必须被彻底清理",
            created_staging.display()
        );
        {
            let captured_frames = frames_2.lock().expect("lock frames_2");
            assert!(
                captured_frames.iter().any(|f| matches!(
                    f,
                    CloneStreamFrame::Progress {
                        phase: ClonePhase::CleaningUp,
                        ..
                    }
                )),
                "Clone 命令构造失败清理期间必须发出 CleaningUp 进度帧，frames={captured_frames:?}"
            );
            assert!(
                matches!(
                    captured_frames.last(),
                    Some(CloneStreamFrame::Failed {
                        cleanup_status: CloneCleanupStatus::Cleaned,
                        ..
                    })
                ),
                "Clone 必须以唯一 Failed(Cleaned) 终帧收尾，frames={captured_frames:?}"
            );
        }

        // 3. Init 前置预检：未指定默认分支、目标目录原不存在、隔离初始化已失败 -> 拒绝且绝不遗留新建空目录
        let init_parent_1 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-init-pre");
        let init_target_1 = init_parent_1.path().join("nested-new").join("new-repo");
        let init_err_1 = init_repo_internal(
            &failing_mgr,
            InitRepoRequest {
                operation_id: "op-r10-init-preflight-fail".to_string(),
                target_path: init_target_1.to_string_lossy().into_owned(),
                default_branch: None,
            },
            InitInternalOptions::default(),
        )
        .await
        .expect_err("隔离初始化已失败且未指定默认分支时 Init 必须直接 fail-closed 拒绝");
        assert_eq!(init_err_1.code, AppErrorCode::IoError);
        assert!(
            !init_target_1.exists() && !init_parent_1.path().join("nested-new").exists(),
            "Init 前置隔离预检失败后绝不得遗留新建的父目录或空目标目录"
        );

        // 4. Init 新建目标目录之后、runner.run_command 预检/启动失败 -> 必须执行恢复清理，不遗留新建空目录
        let init_parent_2 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-init-post-new");
        let init_target_2 = init_parent_2.path().join("created-then-failed");
        let init_data_2 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-init-data-2");
        let init_mgr_2 = src_repo.new_isolated_manager(init_data_2.path());
        let env_for_init_new = init_mgr_2.env_state().clone();
        let init_err_2 = init_repo_internal(
            &init_mgr_2,
            InitRepoRequest {
                operation_id: "op-r10-init-post-create-fail".to_string(),
                target_path: init_target_2.to_string_lossy().into_owned(),
                default_branch: None,
            },
            InitInternalOptions {
                after_dir_created_before_run_hook: Some(Box::new(move |created_dir| {
                    assert!(
                        created_dir.is_dir(),
                        "触发钩子时本次新建目标目录应已存在"
                    );
                    env_for_init_new
                        .mark_isolation_init_failed("injected post-mkdir init isolation fail");
                })),
                ..InitInternalOptions::default()
            },
        )
        .await
        .expect_err("新建目录后隔离失败时 Init 必须返回错误");
        assert_eq!(init_err_2.code, AppErrorCode::IoError);
        assert!(
            !init_target_2.exists(),
            "Init 新建空目标目录后命令预检失败，必须通过恢复清理移除该新建空目录"
        );

        // 5. 对照保护：目标目录原先已存在（空目录），在启动前隔离失败 -> 绝不误删原先已存在的目录
        let init_parent_3 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-init-existing");
        let existing_empty_dir = init_parent_3.path().join("preexisting-empty");
        fs::create_dir(&existing_empty_dir).expect("mkdir preexisting empty dir");
        let init_data_3 = ExclusiveTempDir::new_or_panic("turret-m12-r10-p1-03-init-data-3");
        let init_mgr_3 = src_repo.new_isolated_manager(init_data_3.path());
        let env_for_init_existing = init_mgr_3.env_state().clone();
        let init_err_3 = init_repo_internal(
            &init_mgr_3,
            InitRepoRequest {
                operation_id: "op-r10-init-existing-preserve".to_string(),
                target_path: existing_empty_dir.to_string_lossy().into_owned(),
                default_branch: None,
            },
            InitInternalOptions {
                after_dir_created_before_run_hook: Some(Box::new(move |_| {
                    env_for_init_existing
                        .mark_isolation_init_failed("injected fail for preexisting dir");
                })),
                ..InitInternalOptions::default()
            },
        )
        .await
        .expect_err("原先已存在空目录在启动前隔离失败时 Init 必须返回错误");
        assert_eq!(init_err_3.code, AppErrorCode::IoError);
        assert!(
            existing_empty_dir.is_dir(),
            "Init 失败清理绝不得误删原先已存在的目标目录！"
        );
    });
}
