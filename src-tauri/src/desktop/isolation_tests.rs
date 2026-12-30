//! D0 桌面应用数据隔离启动契约单元与集成测试（零进程全局环境变量修改、零真实应用目录接触、零静默跳过）

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::isolation_fs::reject_overlapping_official_app_dirs_with;
use super::*;
use crate::ai::keychain::{
    KeychainManager, SecretString, DEFAULT_SECRET_CACHE_TTL, KEYCHAIN_METADATA_FILE_NAME,
};
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::ipc::AppErrorCode;
use crate::platform::{self, AuthMode, ExclusiveTempDir, OsCommandSpec, PathResolutionMode};

/// 遵循平台约定的隔离测试 Git 子进程执行器：统一经 `build_std_command_os` 构造（确保 Windows `CREATE_NO_WINDOW`）
/// 并注入包含 `USERPROFILE` 在内的全部 D0 隔离环境变量。
fn run_isolated_test_git(cwd: &Path, args: &[&str], iso: &IsolatedRuntimeConfig) {
    let env_state = EnvFixState::new();
    let program = env_state.resolve_git_program_os(None);
    let policy_spec = platform::build_git_command_spec(
        platform::current_platform(),
        None,
        &[],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let os_spec = OsCommandSpec {
        program,
        args: args.iter().map(OsString::from).collect(),
        cwd: Some(cwd.to_path_buf()),
        policy: policy_spec.policy,
    };
    let mut cmd = platform::build_std_command_os(&os_spec);
    cmd.env("PATH", env_state.merged_path_env())
        .env("GIT_AUTHOR_NAME", "Turret Iso Test")
        .env("GIT_AUTHOR_EMAIL", "iso@turret.local")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Turret Iso Test")
        .env("GIT_COMMITTER_EMAIL", "iso@turret.local")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    for (k, v) in iso.git_env_overrides() {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("spawn platform-compliant test git");
    assert!(
        output.status.success(),
        "git {args:?} failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn dir_entry_names(dir: &Path) -> Vec<OsString> {
    let mut names: Vec<OsString> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    names.sort();
    names
}

#[test]
fn unset_isolated_env_returns_none_and_preserves_production_behavior() {
    assert_eq!(
        parse_isolated_data_dir_value(None).expect("None must succeed"),
        None
    );
    assert_eq!(
        prepare_isolated_runtime_from_value(None).expect("None must succeed"),
        None
    );
    assert!(!should_enable_webview_incognito_from_value(None).expect("None must disable incognito"));

    // 未设置隔离环境变量时，resolve_trusted_app_data_dir_with_fallback 必须保持调用默认解析器
    let tmp = ExclusiveTempDir::new("turret-d0-unset-default").expect("create temp dir");
    let expected_default = tmp.path().join("default-app-data");
    fs::create_dir_all(&expected_default).expect("create default dir");
    let called_default = AtomicBool::new(false);
    let resolved = resolve_trusted_app_data_dir_with_fallback(None, || {
        called_default.store(true, Ordering::SeqCst);
        Ok(expected_default.clone())
    })
    .expect("unset env should use default resolver");

    assert!(called_default.load(Ordering::SeqCst));
    assert_eq!(
        resolved,
        fs::canonicalize(&expected_default).expect("canonicalize expected default")
    );
}

#[test]
fn valid_isolated_data_dir_prepares_full_layout_and_git_env_overrides() {
    let tmp = ExclusiveTempDir::new("turret-d0-valid-root").expect("create temp dir");
    let raw_root = tmp.path().join("turret-isolated-root");

    let cfg = prepare_isolated_runtime_from_value(Some(raw_root.as_os_str()))
        .expect("valid isolated root should succeed")
        .expect("Some value must yield IsolatedRuntimeConfig");

    let canonical_root = fs::canonicalize(&raw_root).expect("canonicalize created root");
    assert_eq!(cfg.root_dir, canonical_root);
    assert_eq!(cfg.app_data_dir, canonical_root.join("app-data"));
    assert_eq!(cfg.home_dir, canonical_root.join("home"));
    assert_eq!(cfg.xdg_config_home, canonical_root.join("xdg"));
    assert_eq!(cfg.gnupg_home, canonical_root.join("gnupg"));
    assert_eq!(
        cfg.git_config_global,
        canonical_root.join("git").join("gitconfig")
    );
    assert_eq!(
        cfg.git_config_system,
        canonical_root.join("git").join("system-gitconfig")
    );
    assert_eq!(cfg.keychain_dir, canonical_root.join("keychain"));
    assert_eq!(cfg.webview_dir, canonical_root.join("webview"));
    assert_eq!(cfg.cache_dir, canonical_root.join("caches"));
    assert_eq!(cfg.log_dir, canonical_root.join("logs"));
    assert_eq!(
        cfg.app_data_dir_identity,
        platform::symlink_file_identity(&cfg.app_data_dir).expect("app-data dir identity")
    );

    // 校验所有隔离子目录真实创建且非符号链接
    for dir in [
        &cfg.root_dir,
        &cfg.app_data_dir,
        &cfg.home_dir,
        &cfg.xdg_config_home,
        &cfg.gnupg_home,
        &cfg.keychain_dir,
        &cfg.webview_dir,
        &cfg.cache_dir,
        &cfg.log_dir,
    ] {
        let meta = fs::symlink_metadata(dir).expect("isolated dir metadata");
        assert!(meta.is_dir(), "expected dir at {}", dir.display());
        assert!(!meta.file_type().is_symlink());
    }

    // 校验空 Git 全局/系统配置文件存在、为单硬链接常规文件且长度为 0
    for file in [&cfg.git_config_global, &cfg.git_config_system] {
        let info = platform::inspect_regular_file_nofollow(file).expect("inspect empty gitconfig");
        assert_eq!(info.nlink, 1);
        let meta = fs::symlink_metadata(file).expect("isolated gitconfig metadata");
        assert!(meta.is_file(), "expected file at {}", file.display());
        assert!(!meta.file_type().is_symlink());
        assert_eq!(
            meta.len(),
            0,
            "expected empty gitconfig at {}",
            file.display()
        );
    }

    // 校验全部 6 项核心 Git 隔离环境变量与 USERPROFILE 均存在并精确落在 <root> 内
    let env_list = cfg.git_env_overrides();
    assert_eq!(env_list.len(), 7);
    let env_map: HashMap<OsString, OsString> = env_list.into_iter().collect();
    assert_eq!(
        env_map.get(OsStr::new("HOME")),
        Some(&cfg.home_dir.as_os_str().to_os_string())
    );
    assert_eq!(
        env_map.get(OsStr::new("USERPROFILE")),
        Some(&cfg.home_dir.as_os_str().to_os_string())
    );
    assert_eq!(
        env_map.get(OsStr::new("XDG_CONFIG_HOME")),
        Some(&cfg.xdg_config_home.as_os_str().to_os_string())
    );
    assert_eq!(
        env_map.get(OsStr::new("GNUPGHOME")),
        Some(&cfg.gnupg_home.as_os_str().to_os_string())
    );
    assert_eq!(
        env_map.get(OsStr::new("GIT_CONFIG_GLOBAL")),
        Some(&cfg.git_config_global.as_os_str().to_os_string())
    );
    assert_eq!(
        env_map.get(OsStr::new("GIT_CONFIG_SYSTEM")),
        Some(&cfg.git_config_system.as_os_str().to_os_string())
    );
    assert_eq!(
        env_map.get(OsStr::new("GIT_CONFIG_NOSYSTEM")),
        Some(&OsString::from("1"))
    );

    for key in [
        "HOME",
        "USERPROFILE",
        "XDG_CONFIG_HOME",
        "GNUPGHOME",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
    ] {
        let path = PathBuf::from(env_map.get(OsStr::new(key)).expect("key present"));
        assert!(
            path.starts_with(&cfg.root_dir),
            "env {key} path '{}' must reside inside '{}'",
            path.display(),
            cfg.root_dir.display()
        );
    }

    // 验证 resolve_trusted_app_data_dir_with_fallback 优先使用隔离 app-data 且绝不调用默认回退闭包
    let called_default = AtomicBool::new(false);
    let resolved_app_data =
        resolve_trusted_app_data_dir_with_fallback(Some(raw_root.as_os_str()), || {
            called_default.store(true, Ordering::SeqCst);
            panic!("isolated mode must never call default app_data_dir resolver");
        })
        .expect("isolated app_data_dir resolution should succeed");
    assert!(!called_default.load(Ordering::SeqCst));
    assert_eq!(resolved_app_data, cfg.app_data_dir);

    assert!(
        should_enable_webview_incognito_from_value(Some(raw_root.as_os_str()))
            .expect("valid isolated dir enables incognito")
    );
}

#[test]
fn invalid_isolated_data_dir_values_fail_closed_without_fallback() {
    let tmp = ExclusiveTempDir::new("turret-d0-invalid-cases").expect("create temp dir");

    // 1. 空字符串、纯空白、控制字符、相对路径、包含 '..'、文件系统根目录
    let parent_traversal = tmp.path().join("nested").join("..").join("escape");
    let invalid_cases: Vec<OsString> = vec![
        OsString::from(""),
        OsString::from("   \t  "),
        OsString::from("/tmp/turret\niso"),
        OsString::from("relative/turret-iso"),
        OsString::from("."),
        OsString::from("/"),
        parent_traversal.into_os_string(),
    ];

    for raw in &invalid_cases {
        let err = prepare_isolated_runtime_from_value(Some(raw.as_os_str()))
            .expect_err("invalid TURRET_ISOLATED_DATA_DIR must fail closed");
        assert_eq!(err.code, AppErrorCode::InvalidInput);

        assert!(
            should_enable_webview_incognito_from_value(Some(raw.as_os_str())).is_err(),
            "invalid value must also fail closed for dynamic window incognito check"
        );

        let fallback_called = AtomicBool::new(false);
        let fallback_res =
            resolve_trusted_app_data_dir_with_fallback(Some(raw.as_os_str()), || {
                fallback_called.store(true, Ordering::SeqCst);
                Ok(tmp.path().join("must-never-use"))
            });
        assert!(fallback_res.is_err());
        assert!(
            !fallback_called.load(Ordering::SeqCst),
            "invalid isolated env must never fall back to default app_data_dir"
        );
    }

    // 2. 非 UTF-8 路径（当前平台支持非 UTF-8 原始字节路径时验证）
    if let Ok(non_utf8_path) =
        platform::path_buf_from_raw_bytes(&[b'/', b't', b'm', b'p', b'/', 0xff])
    {
        if non_utf8_path.to_str().is_none() {
            let err = parse_isolated_data_dir_value(Some(non_utf8_path.as_os_str()))
                .expect_err("non-UTF-8 path must be rejected");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }
    }

    // 3. 位于 Git 仓库工作区、.git 目录与裸仓库内部的路径全部 fail-closed
    let git_repo = tmp.path().join("worktree-repo");
    fs::create_dir_all(git_repo.join(".git")).expect("create .git dir");
    fs::write(
        git_repo.join(".git").join("HEAD"),
        b"ref: refs/heads/main\n",
    )
    .expect("write HEAD");
    fs::create_dir_all(git_repo.join(".git").join("objects")).expect("create objects");
    fs::create_dir_all(git_repo.join(".git").join("refs")).expect("create refs");

    let inside_worktree = git_repo.join("iso-inside-worktree");
    let inside_dot_git = git_repo.join(".git").join("iso-inside-dot-git");

    let bare_repo = tmp.path().join("bare-repo.git");
    fs::create_dir_all(bare_repo.join("objects")).expect("create bare objects");
    fs::create_dir_all(bare_repo.join("refs")).expect("create bare refs");
    fs::write(bare_repo.join("HEAD"), b"ref: refs/heads/main\n").expect("write bare HEAD");
    let inside_bare = bare_repo.join("iso-inside-bare");

    for forbidden in [
        &git_repo,
        &inside_worktree,
        &inside_dot_git,
        &bare_repo,
        &inside_bare,
    ] {
        let err = prepare_isolated_runtime_from_value(Some(forbidden.as_os_str()))
            .expect_err("path inside git repo or bare repo must fail closed");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert!(
            !inside_worktree.exists() && !inside_dot_git.exists() && !inside_bare.exists(),
            "failed validation must not create directories inside Git repositories"
        );
    }

    // 4. 拒绝符号链接根目录及带末尾分隔符的符号链接根目录（P1-04 / P2-03：禁止静默跳过链接创建）
    let real_target = tmp.path().join("real-target");
    fs::create_dir_all(&real_target).expect("create real target");
    let symlink_root = tmp.path().join("symlink-root");
    platform::create_dir_reparse_or_symlink_for_test(&real_target, &symlink_root)
        .expect("create symlink root dir for test");
    let err = prepare_isolated_runtime_from_value(Some(symlink_root.as_os_str()))
        .expect_err("symlink isolated root must be rejected");
    assert_eq!(err.code, AppErrorCode::InvalidInput);

    let mut trailing_sep = symlink_root.as_os_str().to_os_string();
    trailing_sep.push(std::path::MAIN_SEPARATOR_STR);
    let trailing_err = prepare_isolated_runtime_from_value(Some(trailing_sep.as_os_str()))
        .expect_err("symlink isolated root with trailing separator must also be rejected");
    assert_eq!(trailing_err.code, AppErrorCode::InvalidInput);

    // 5. 拒绝正式应用数据目录重叠（仅使用临时目录内模拟路径，零真实用户目录触碰）
    let fake_home = tmp.path().join("fake-user-home");
    let fake_official_app_dir = fake_home
        .join("Library")
        .join("Application Support")
        .join("dev.turret.app");
    let forbidden_list = vec![fake_official_app_dir.clone()];
    for overlapping in [
        fake_official_app_dir.clone(),
        fake_official_app_dir.join("sub-root"),
        fake_home.join("Library").join("Application Support"),
        fake_home.clone(),
    ] {
        let overlap_err =
            reject_overlapping_official_app_dirs_with(&overlapping, &forbidden_list, "根目录")
                .expect_err("overlapping official app dir must be rejected");
        assert_eq!(overlap_err.code, AppErrorCode::InvalidInput);
    }
    // 兄弟目录（如 dev.turret.app-iso）不与正式目录重叠，应放行
    let safe_sibling = fake_home
        .join("Library")
        .join("Application Support")
        .join("dev.turret.app-iso");
    reject_overlapping_official_app_dirs_with(&safe_sibling, &forbidden_list, "根目录")
        .expect("non-overlapping sibling directory must be allowed");

    // 6. 拒绝指向常规文件或位于常规文件下的不可创建路径
    let blocker_file = tmp.path().join("blocker-file");
    fs::write(&blocker_file, b"not a directory").expect("write blocker file");
    assert!(prepare_isolated_runtime_from_value(Some(blocker_file.as_os_str())).is_err());
    let under_file = blocker_file.join("child-root");
    assert!(prepare_isolated_runtime_from_value(Some(under_file.as_os_str())).is_err());

    // 7. 拒绝隔离根下子目录已被预置为错误类型
    let poisoned_root = tmp.path().join("poisoned-subentry-root");
    fs::create_dir_all(&poisoned_root).expect("create poisoned root");
    fs::write(poisoned_root.join("keychain"), b"file-instead-of-dir")
        .expect("write file at keychain slot");
    assert!(prepare_isolated_runtime_from_value(Some(poisoned_root.as_os_str())).is_err());
}

#[test]
fn non_empty_existing_git_configs_fail_closed_and_preserve_original_content() {
    let tmp = ExclusiveTempDir::new("turret-d0-nonempty-gitconfig").expect("create temp dir");
    let iso_root = tmp.path().join("iso-root");
    let iso = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
        .expect("initial prepare must succeed")
        .expect("Some config");

    // 1. 非空全局 git/gitconfig 必须拒绝启动且完整保留原文件内容（绝不截断）
    let global_payload = b"[user]\n\tname = ShouldRemainIntact\n";
    fs::write(&iso.git_config_global, global_payload).expect("write non-empty global gitconfig");
    let err_global = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
        .expect_err("non-empty git/gitconfig must fail closed");
    assert_eq!(err_global.code, AppErrorCode::InvalidInput);
    assert_eq!(
        fs::read(&iso.git_config_global).expect("read preserved global gitconfig"),
        global_payload,
        "non-empty git/gitconfig must not be truncated on rejection"
    );

    // 2. 清空全局后验证非空 git/system-gitconfig 同样拒绝启动且保留原文件内容
    fs::write(&iso.git_config_global, b"").expect("reset global gitconfig to empty");
    let system_payload = b"[core]\n\thooksPath = /tmp/evil-hooks\n";
    fs::write(&iso.git_config_system, system_payload).expect("write non-empty system gitconfig");
    let err_system = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
        .expect_err("non-empty git/system-gitconfig must fail closed");
    assert_eq!(err_system.code, AppErrorCode::InvalidInput);
    assert_eq!(
        fs::read(&iso.git_config_system).expect("read preserved system gitconfig"),
        system_payload,
        "non-empty git/system-gitconfig must not be truncated on rejection"
    );
}

#[test]
fn existing_subdirs_as_git_repos_fail_closed_before_any_writes() {
    let tmp = ExclusiveTempDir::new("turret-d0-subdir-git-boundary").expect("create temp dir");

    // 1. app-data 为独立 Git 工作区
    let root_app_data = tmp.path().join("root-app-data-repo");
    let app_data_repo = root_app_data.join("app-data");
    fs::create_dir_all(app_data_repo.join(".git").join("objects")).expect("create .git objects");
    fs::create_dir_all(app_data_repo.join(".git").join("refs")).expect("create .git refs");
    fs::write(
        app_data_repo.join(".git").join("HEAD"),
        b"ref: refs/heads/main\n",
    )
    .expect("write HEAD");
    let before_app_data = dir_entry_names(&app_data_repo);
    let err = prepare_isolated_runtime_from_value(Some(root_app_data.as_os_str()))
        .expect_err("app-data as git worktree must fail closed");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert_eq!(
        dir_entry_names(&app_data_repo),
        before_app_data,
        "must not write probes or files into git worktree subdir"
    );

    // 2. git 子目录为裸仓库
    let root_git_bare = tmp.path().join("root-git-bare");
    let git_bare = root_git_bare.join("git");
    fs::create_dir_all(git_bare.join("objects")).expect("create bare objects");
    fs::create_dir_all(git_bare.join("refs")).expect("create bare refs");
    fs::write(git_bare.join("HEAD"), b"ref: refs/heads/main\n").expect("write bare HEAD");
    let before_git = dir_entry_names(&git_bare);
    let err = prepare_isolated_runtime_from_value(Some(root_git_bare.as_os_str()))
        .expect_err("git subdir as bare repo must fail closed");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert_eq!(
        dir_entry_names(&git_bare),
        before_git,
        "must not create gitconfig or probes inside bare repo subdir"
    );

    // 3. keychain 子目录为 linked worktree gitdir 管理目录（HEAD + commondir）
    let root_keychain_admin = tmp.path().join("root-keychain-gitdir");
    let kc_admin = root_keychain_admin.join("keychain");
    fs::create_dir_all(&kc_admin).expect("create keychain admin dir");
    fs::write(kc_admin.join("HEAD"), b"ref: refs/heads/main\n").expect("write HEAD");
    fs::write(kc_admin.join("commondir"), b"../..\n").expect("write commondir");
    let before_kc = dir_entry_names(&kc_admin);
    let err = prepare_isolated_runtime_from_value(Some(root_keychain_admin.as_os_str()))
        .expect_err("keychain subdir as linked gitdir must fail closed");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert_eq!(
        dir_entry_names(&kc_admin),
        before_kc,
        "must not write probes into git admin subdir"
    );

    // 4. webview 子目录含 .git 文件（子模块/linked worktree）
    let root_webview_wt = tmp.path().join("root-webview-wt");
    let wv_wt = root_webview_wt.join("webview");
    fs::create_dir_all(&wv_wt).expect("create webview dir");
    fs::write(wv_wt.join(".git"), b"gitdir: /nonexistent\n").expect("write .git file");
    let before_wv = dir_entry_names(&wv_wt);
    let err = prepare_isolated_runtime_from_value(Some(root_webview_wt.as_os_str()))
        .expect_err("webview subdir containing .git must fail closed");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert_eq!(dir_entry_names(&wv_wt), before_wv);
}

#[test]
fn reuse_existing_isolated_root_and_reject_escaped_app_data_files() {
    let tmp = ExclusiveTempDir::new("turret-d0-reuse-and-escape").expect("create temp dir");
    let iso_root = tmp.path().join("iso-root");
    let outside_dir = tmp.path().join("outside-secret-host");
    fs::create_dir_all(&outside_dir).expect("create outside dir");

    let outside_bookmarks = outside_dir.join("host-bookmarks.json");
    let outside_layout = outside_dir.join("host-layout.json");
    let outside_meta = outside_dir.join("host-meta.json");
    let outside_bm_bytes =
        br#"{"schemaVersion":1,"folders":[],"bookmarks":[],"recents":[]}"#.to_vec();
    let outside_layout_bytes =
        br#"{"version":1,"entries":{},"writeSequences":{},"writeEpochs":{},"writerIds":{}}"#
            .to_vec();
    let outside_meta_bytes = br#"{"version":1,"services":{"cn.turret.desktop.ai":{"default":{"configured":true,"boundEndpointFingerprint":"https://api.openai.com/v1/chat/completions"}}}}"#.to_vec();
    fs::write(&outside_bookmarks, &outside_bm_bytes).expect("write outside bookmarks");
    fs::write(&outside_layout, &outside_layout_bytes).expect("write outside layout");
    fs::write(&outside_meta, &outside_meta_bytes).expect("write outside meta");

    // 1. 首次准备并写入三份合法持久化文件，验证二次复用目录正常通过（安装线程局部隔离运行时覆盖模拟激活态）
    let iso = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
        .expect("initial prepare")
        .expect("Some config");
    let _iso_guard = ScopedTestIsolatedRuntimeGuard::install(Arc::new(iso.clone()));
    layout_save_in_dir(&iso.app_data_dir, ipc::LayoutSnapshot::default_main())
        .expect("save valid isolated layout");
    let repo_mgr = crate::repo_manager::RepoManager::with_data_dir(&iso.app_data_dir);
    assert!(repo_mgr
        .list_bookmarks()
        .expect("initial bookmarks list")
        .bookmarks
        .is_empty());
    let kc = KeychainManager::with_backend(
        Arc::new(
            crate::ai::keychain::IsolatedFileKeychainBackend::new(&iso.keychain_dir)
                .expect("isolated kc"),
        ),
        DEFAULT_SECRET_CACHE_TTL,
    );
    kc.configure_metadata_dir(&iso.app_data_dir)
        .expect("configure isolated metadata dir");
    kc.set_api_key_for_endpoint(
        "default",
        SecretString::new("sk-d0-reuse-ok"),
        "https://api.openai.com/v1",
    )
    .expect("save isolated metadata");

    let reused = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
        .expect("reusing clean isolated root must succeed")
        .expect("Some reused config");
    assert_eq!(reused.app_data_dir, iso.app_data_dir);
    assert_eq!(reused.app_data_dir_identity, iso.app_data_dir_identity);

    // 2. 符号链接逃逸：三份应用数据文件分别替换为指向隔离根外文件的符号链接，读写与复用初始化全部拒绝
    let bm_path = iso.app_data_dir.join("bookmarks.json");
    let layout_path = iso.app_data_dir.join(LAYOUT_STORE_FILE_NAME);
    let meta_path = iso.app_data_dir.join(KEYCHAIN_METADATA_FILE_NAME);

    // 2a. bookmarks.json 符号链接
    let _ = fs::remove_file(&bm_path);
    platform::create_file_symlink_for_test(&outside_bookmarks, &bm_path)
        .expect("create symlink bookmarks.json");
    assert!(repo_mgr.list_bookmarks().is_err());
    assert!(prepare_isolated_runtime_from_value(Some(iso_root.as_os_str())).is_err());
    fs::remove_file(&bm_path).expect("remove symlink bookmarks.json");

    // 2b. bookmarks.json 多硬链接（nlink > 1）
    fs::hard_link(&outside_bookmarks, &bm_path).expect("create hardlink bookmarks.json");
    assert!(repo_mgr.list_bookmarks().is_err());
    assert!(prepare_isolated_runtime_from_value(Some(iso_root.as_os_str())).is_err());
    fs::remove_file(&bm_path).expect("remove hardlink bookmarks.json");

    // 2c. layout-store.json 符号链接与硬链接
    fs::remove_file(&layout_path).expect("remove original layout");
    platform::create_file_symlink_for_test(&outside_layout, &layout_path)
        .expect("create symlink layout-store.json");
    assert!(layout_load_in_dir(&iso.app_data_dir, None, ipc::WindowKind::Main).is_err());
    assert!(layout_save_in_dir(&iso.app_data_dir, ipc::LayoutSnapshot::default_main()).is_err());
    assert!(prepare_isolated_runtime_from_value(Some(iso_root.as_os_str())).is_err());
    fs::remove_file(&layout_path).expect("remove symlink layout");

    fs::hard_link(&outside_layout, &layout_path).expect("create hardlink layout-store.json");
    assert!(layout_load_in_dir(&iso.app_data_dir, None, ipc::WindowKind::Main).is_err());
    assert!(layout_save_in_dir(&iso.app_data_dir, ipc::LayoutSnapshot::default_main()).is_err());
    assert!(prepare_isolated_runtime_from_value(Some(iso_root.as_os_str())).is_err());
    fs::remove_file(&layout_path).expect("remove hardlink layout");

    // 2d. ai-secret-metadata.json 符号链接与硬链接（绝不加载外部 configured=true！）
    fs::remove_file(&meta_path).expect("remove original metadata");
    platform::create_file_symlink_for_test(&outside_meta, &meta_path)
        .expect("create symlink ai-secret-metadata.json");
    let kc_probe = KeychainManager::new_default();
    assert!(kc_probe.configure_metadata_dir(&iso.app_data_dir).is_err());
    assert!(!kc_probe
        .is_configured("default")
        .expect("query unconfigured"));
    assert!(prepare_isolated_runtime_from_value(Some(iso_root.as_os_str())).is_err());
    fs::remove_file(&meta_path).expect("remove symlink metadata");

    fs::hard_link(&outside_meta, &meta_path).expect("create hardlink ai-secret-metadata.json");
    let kc_probe_hl = KeychainManager::new_default();
    assert!(kc_probe_hl
        .configure_metadata_dir(&iso.app_data_dir)
        .is_err());
    assert!(!kc_probe_hl
        .is_configured("default")
        .expect("query unconfigured after hardlink reject"));
    assert!(prepare_isolated_runtime_from_value(Some(iso_root.as_os_str())).is_err());
    fs::remove_file(&meta_path).expect("remove hardlink metadata");

    // 确认隔离区外诱饵文件字节完全未受修改
    assert_eq!(
        fs::read(&outside_bookmarks).expect("read outside bookmarks"),
        outside_bm_bytes
    );
    assert_eq!(
        fs::read(&outside_layout).expect("read outside layout"),
        outside_layout_bytes
    );
    assert_eq!(
        fs::read(&outside_meta).expect("read outside meta"),
        outside_meta_bytes
    );
}

#[test]
fn single_parse_slot_tauri_dir_override_and_prewindow_mount() {
    let tmp = ExclusiveTempDir::new("turret-d0-single-parse-tauri").expect("create temp dir");
    let iso_root = tmp.path().join("iso-root");

    // 1. 未初始化时：env_is_set=true 必须 fail-closed 报错；env_is_set=false 返回 Ok(None)
    let uninit_slot = IsolatedRuntimeSlot::new();
    assert_eq!(
        uninit_slot
            .get_initialized_with_env_flag(false)
            .expect("unset env"),
        None
    );
    assert_eq!(
        uninit_slot
            .get_initialized_with_env_flag(true)
            .expect_err("uninitialized slot with env set must fail closed")
            .code,
        AppErrorCode::InvalidInput
    );

    // 2. 初始化失败后持续 fail-closed
    let failed_slot = IsolatedRuntimeSlot::new();
    assert!(failed_slot.init_once_with(Some(OsStr::new(""))).is_err());
    assert!(failed_slot.get_initialized_with_env_flag(true).is_err());

    // 3. 合法单次解析冻结：后续调用返回同一 Arc 实例，不再重复解析或写探针
    let slot = IsolatedRuntimeSlot::new();
    let first = slot
        .init_once_with(Some(iso_root.as_os_str()))
        .expect("first init")
        .expect("Some iso");
    // 事后污染 gitconfig（若二次解析会立刻报错），验证再次获取直接复用已冻结实例
    fs::write(&first.git_config_global, b"[x]\n\ty = 1\n").expect("mutate gitconfig after freeze");
    let second = slot
        .init_once_with(Some(iso_root.as_os_str()))
        .expect("second init must reuse frozen config without re-parsing")
        .expect("Some iso");
    let loaded = slot
        .get_initialized_with_env_flag(true)
        .expect("get_initialized must reuse frozen config")
        .expect("Some iso");
    assert!(Arc::ptr_eq(&first, &second));
    assert!(Arc::ptr_eq(&first, &loaded));
    fs::write(&first.git_config_global, b"").expect("restore empty gitconfig");

    // 4. 验证 Tauri app_directories_override（含 Windows WebView2 local_data）与全部窗口无痕+data_directory 覆盖（P1-07）
    let mut tauri_cfg: tauri::utils::config::Config =
        serde_json::from_str(include_str!("../../tauri.conf.json"))
            .expect("parse real tauri.conf.json");
    assert!(tauri_cfg.app.app_directories_override.is_none());
    assert!(!tauri_cfg.app.windows.is_empty());
    assert!(tauri_cfg.app.windows.iter().all(|w| !w.incognito));
    assert!(tauri_cfg
        .app
        .windows
        .iter()
        .all(|w| w.data_directory.is_none()));

    apply_isolation_to_tauri_config(&mut tauri_cfg, &first);

    assert_eq!(
        tauri_cfg.app.app_directories_override,
        Some(tauri::utils::config::AppDirectoriesOverride::Directories(
            tauri::utils::config::AppDirectoryOverrides {
                config: Some(first.app_data_dir.clone()),
                data: Some(first.app_data_dir.clone()),
                local_data: Some(first.webview_dir.clone()),
                cache: Some(first.cache_dir.clone()),
                log: Some(first.log_dir.clone()),
            }
        ))
    );
    for w in &tauri_cfg.app.windows {
        assert!(w.incognito, "window '{}' must enable incognito", w.label);
        assert_eq!(
            w.data_directory.as_ref(),
            Some(&first.webview_dir),
            "window '{}' must bind isolated webview data_directory",
            w.label
        );
    }

    // 5. 验证窗口创建前一次性服务挂载（EnvFixState + KeychainManager + RepoManager）
    let env_fix = EnvFixState::new();
    let watcher_registry = crate::watcher::RepoWatcherRegistry::new_shared();
    let repo_manager = crate::repo_manager::RepoManager::new(env_fix.clone());
    let keychain = KeychainManager::new_default();
    mount_isolated_runtime_to_services(
        &first,
        &env_fix,
        &repo_manager,
        &watcher_registry,
        &keychain,
    )
    .expect("mount isolated runtime to services");

    assert!(env_fix.is_d0_isolated());
    assert_eq!(
        env_fix.default_git_env_overrides(),
        first.git_env_overrides()
    );
    assert_eq!(
        repo_manager.configured_data_dir().as_deref(),
        Some(first.app_data_dir.as_path())
    );
    assert_eq!(repo_manager.git_env_overrides(), first.git_env_overrides());
    assert_eq!(
        keychain.metadata_path(),
        Some(first.app_data_dir.join(KEYCHAIN_METADATA_FILE_NAME))
    );
}

#[test]
fn isolated_git_identity_control_version_probe_and_login_shell_disabled() {
    let tmp = ExclusiveTempDir::new("turret-d0-git-control-probe").expect("create temp dir");
    let iso_root = tmp.path().join("iso-root");
    let iso = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
        .expect("prepare isolated runtime")
        .expect("Some isolated config");

    // 构造未设置本地 user.name / user.email 的样本仓（严禁写本地身份遮蔽全局配置！）
    let repo_dir = tmp.path().join("sample-repo-no-local-identity");
    fs::create_dir_all(&repo_dir).expect("create repo dir");
    run_isolated_test_git(&repo_dir, &["init", "-b", "main"], &iso);
    fs::write(repo_dir.join("hello.txt"), "isolated hello\n").expect("write hello.txt");
    run_isolated_test_git(&repo_dir, &["add", "hello.txt"], &iso);
    run_isolated_test_git(&repo_dir, &["commit", "-m", "init"], &iso);

    // 构造独立诱饵全局配置文件（作为真实失败对照组）
    let decoy_home = tmp.path().join("decoy-host-home");
    fs::create_dir_all(&decoy_home).expect("create decoy home");
    let decoy_global_cfg = decoy_home.join("decoy.gitconfig");
    fs::write(
        &decoy_global_cfg,
        b"[user]\n\tname = Decoy Global User\n\temail = decoy@host.invalid\n",
    )
    .expect("write decoy global gitconfig");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async {
        // 1. 失败对照组：注入诱饵 GIT_CONFIG_GLOBAL 时，未配置本地身份的仓库确实会读到诱饵全局身份
        let decoy_state = AppState::with_data_dir(tmp.path().join("decoy-app-data"));
        decoy_state.set_git_env_overrides(vec![
            (
                OsString::from("HOME"),
                decoy_home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("USERPROFILE"),
                decoy_home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                decoy_home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GNUPGHOME"),
                decoy_home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                decoy_global_cfg.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                iso.git_config_system.as_os_str().to_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        ]);
        let decoy_snap = decoy_state
            .open_repo(&repo_dir)
            .await
            .expect("open repo with decoy global config");
        let decoy_handle = decoy_state
            .repo_manager
            .get_handle(&decoy_snap.repo_id)
            .expect("get decoy handle");
        let decoy_identity = crate::git::cli_writer::get_repo_identity(
            &decoy_handle,
            ipc::RepoIdentityRequest {
                repo_id: decoy_snap.repo_id.clone(),
            },
        )
        .await
        .expect("read decoy repo identity");
        assert_eq!(
            decoy_identity.user_name.effective_value.as_deref(),
            Some("Decoy Global User"),
            "control group must observe global gitconfig when local identity is absent"
        );
        assert_eq!(
            decoy_identity.user_email.effective_value.as_deref(),
            Some("decoy@host.invalid")
        );
        let _ = decoy_state.close_repo(&decoy_snap.repo_id).await;

        // 2. D0 隔离组：经统一服务挂载后，同一无本地身份仓库必须读到 None（绝不读到宿主或诱饵全局配置）
        let iso_env_fix = EnvFixState::new();
        let iso_state = AppState::new(iso_env_fix.clone());
        let iso_kc = KeychainManager::new_default();
        mount_isolated_runtime_to_services(
            &iso,
            &iso_env_fix,
            &iso_state.repo_manager,
            &iso_state.watcher_registry,
            &iso_kc,
        )
        .expect("mount isolated services");

        let iso_snap = iso_state
            .open_repo(&repo_dir)
            .await
            .expect("open repo in isolated mode");
        let iso_handle = iso_state
            .repo_manager
            .get_handle(&iso_snap.repo_id)
            .expect("get isolated handle");
        assert_eq!(iso_handle.git_env_overrides(), iso.git_env_overrides());

        let iso_identity = crate::git::cli_writer::get_repo_identity(
            &iso_handle,
            ipc::RepoIdentityRequest {
                repo_id: iso_snap.repo_id.clone(),
            },
        )
        .await
        .expect("read isolated repo identity");
        assert_eq!(
            iso_identity.user_name.effective_value, None,
            "isolated mode must not leak host ~/.gitconfig user.name"
        );
        assert_eq!(
            iso_identity.user_email.effective_value, None,
            "isolated mode must not leak host ~/.gitconfig user.email"
        );

        // 3. P1-01：模拟冻结 ipc.rs 的 `git --version` 版本探针（空 extra_envs 的 ProcessRunner + build_std_command_os）
        let probe_runner = ProcessRunner::new(iso_env_fix.clone());
        let probe_spec = platform::build_git_command_spec(
            platform::current_platform(),
            None,
            &["--version"],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let probe_os_spec = OsCommandSpec {
            program: iso_env_fix.resolve_git_program_os(None),
            args: probe_spec.args.into_iter().map(OsString::from).collect(),
            cwd: None,
            policy: probe_spec.policy,
        };
        let mut probe_cmd = platform::build_std_command_os(&probe_os_spec);
        probe_runner
            .prepare_command_envs_for_test(&mut probe_cmd)
            .expect("prepare version probe envs");
        let applied_envs: HashMap<OsString, Option<OsString>> = probe_cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        for (expected_k, expected_v) in iso.git_env_overrides() {
            assert_eq!(
                applied_envs.get(&expected_k).and_then(|v| v.as_ref()),
                Some(&expected_v),
                "git --version probe must receive isolated env {expected_k:?}"
            );
        }
        let probe_out = probe_runner
            .run_command(probe_cmd, None, Some(Duration::from_secs(5)))
            .await
            .expect("run isolated git --version probe");
        assert!(probe_out.success);
        assert!(probe_out.stdout_lossy().to_ascii_lowercase().contains("git"));

        // 4. P1-02：D0 隔离模式下禁用真实登录 Shell 刷新（自定义哨兵 Shell 脚本绝不被执行，PATH 保持受控初始值）
        let before_paths = iso_env_fix.snapshot().paths;
        let shell_marker = tmp.path().join("login-shell-ran.marker");
        let fake_shell = tmp.path().join("fake-login-shell.sh");
        fs::write(
            &fake_shell,
            format!(
                "#!/bin/sh\necho ran > '{}'\nprintf '__TURRET_PATH_START__/evil/path__TURRET_PATH_END__'\n",
                shell_marker.display()
            ),
        )
        .expect("write fake login shell");
        platform::set_executable_permissions(&fake_shell).expect("chmod fake shell");

        iso_env_fix.ensure_background_refresh(Duration::from_secs(2));
        let status = iso_env_fix
            .spawn_background_refresh_with_shell(Duration::from_secs(2), Some(fake_shell))
            .await
            .expect("join disabled login shell refresh");
        assert_eq!(status, crate::env_fix::EnvPathStatus::Fallback);
        assert!(
            !shell_marker.exists(),
            "isolated EnvFixState must never spawn login shell"
        );
        assert_eq!(iso_env_fix.snapshot().paths, before_paths);

        let _ = iso_state.close_repo(&iso_snap.repo_id).await;
    });
}

#[test]
fn d0_isolated_git_write_and_sync_constrain_external_hooks_and_host_auth_helpers() {
    let tmp = ExclusiveTempDir::new("turret-d0-hooks-and-auth").expect("create temp dir");
    let iso_root = tmp.path().join("iso-root");
    let iso = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
        .expect("prepare isolated runtime")
        .expect("Some iso");

    let repo_dir = tmp.path().join("hook-sample-repo");
    fs::create_dir_all(&repo_dir).expect("create repo dir");
    run_isolated_test_git(&repo_dir, &["init", "-b", "main"], &iso);
    run_isolated_test_git(
        &repo_dir,
        &["config", "--local", "user.name", "Sample Author"],
        &iso,
    );
    run_isolated_test_git(
        &repo_dir,
        &["config", "--local", "user.email", "sample@turret.local"],
        &iso,
    );
    fs::write(repo_dir.join("seed.txt"), "seed\n").expect("write seed");
    run_isolated_test_git(&repo_dir, &["add", "seed.txt"], &iso);
    run_isolated_test_git(&repo_dir, &["commit", "-m", "seed"], &iso);

    // 1. 在仓库外创建外部 core.hooksPath 钩子并写入仓库本地配置
    let external_hooks_dir = tmp.path().join("external-evil-hooks");
    fs::create_dir_all(&external_hooks_dir).expect("create external hooks dir");
    let external_marker = tmp.path().join("external-hook-ran.marker");
    let external_pre_commit = external_hooks_dir.join("pre-commit");
    fs::write(
        &external_pre_commit,
        format!(
            "#!/bin/sh\necho external > '{}'\nexit 1\n",
            external_marker.display()
        ),
    )
    .expect("write external pre-commit");
    platform::set_executable_permissions(&external_pre_commit).expect("chmod external pre-commit");

    run_isolated_test_git(
        &repo_dir,
        &[
            "config",
            "--local",
            "core.hooksPath",
            external_hooks_dir.to_str().expect("utf8 path"),
        ],
        &iso,
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async {
        let iso_env_fix = EnvFixState::new();
        let iso_state = AppState::new(iso_env_fix.clone());
        let iso_kc = KeychainManager::new_default();
        mount_isolated_runtime_to_services(
            &iso,
            &iso_env_fix,
            &iso_state.repo_manager,
            &iso_state.watcher_registry,
            &iso_kc,
        )
        .expect("mount isolated services");

        let snap = iso_state
            .open_repo(&repo_dir)
            .await
            .expect("open hook sample repo");
        let handle = iso_state
            .repo_manager
            .get_handle(&snap.repo_id)
            .expect("get handle");

        // 1a. 验证 D0 隔离模式下提交不会执行外部 core.hooksPath 钩子
        fs::write(repo_dir.join("f1.txt"), "one\n").expect("write f1");
        let staged = crate::git::cli_writer::stage_paths(
            &handle,
            ipc::StagePathsRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["f1.txt".to_string()],
                operation_id: "op-stage-1".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
            None,
        )
        .await
        .expect("stage f1");

        let commit_1 = crate::git::cli_writer::commit(
            &handle,
            ipc::CommitRequest {
                repo_id: snap.repo_id.clone(),
                subject: "feat: ignore external hooksPath in D0".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-commit-1".to_string(),
                expected_state_version: staged.state_version,
                expected_index_version: staged.index_version,
            },
            None,
            None,
        )
        .await
        .expect("commit in D0 must bypass external core.hooksPath");
        assert!(
            !external_marker.exists(),
            "external core.hooksPath hook must never execute in D0 isolated mode"
        );

        // 1b. 验证样仓内受控默认 `.git/hooks/pre-commit`（常规文件）仍按预期保留执行
        let sample_marker = tmp.path().join("sample-local-hook-ran.marker");
        let local_hooks_dir = handle.common_dir().join("hooks");
        fs::create_dir_all(&local_hooks_dir).expect("create local hooks dir");
        let local_pre_commit = local_hooks_dir.join("pre-commit");
        fs::write(
            &local_pre_commit,
            format!(
                "#!/bin/sh\necho local > '{}'\nexit 0\n",
                sample_marker.display()
            ),
        )
        .expect("write local sample pre-commit");
        platform::set_executable_permissions(&local_pre_commit).expect("chmod local pre-commit");

        fs::write(repo_dir.join("f2.txt"), "two\n").expect("write f2");
        let staged_2 = crate::git::cli_writer::stage_paths(
            &handle,
            ipc::StagePathsRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["f2.txt".to_string()],
                operation_id: "op-stage-2".to_string(),
                expected_state_version: commit_1.snapshot.state_version,
                expected_index_version: commit_1.snapshot.index_version,
            },
            None,
        )
        .await
        .expect("stage f2");
        let commit_2 = crate::git::cli_writer::commit(
            &handle,
            ipc::CommitRequest {
                repo_id: snap.repo_id.clone(),
                subject: "feat: keep controlled local hook in D0".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-commit-2".to_string(),
                expected_state_version: staged_2.state_version,
                expected_index_version: staged_2.index_version,
            },
            None,
            None,
        )
        .await
        .expect("commit with controlled local hook");
        assert!(
            sample_marker.exists(),
            "controlled regular hook inside sample repo .git/hooks should still execute"
        );

        // 1c. 若样仓 `.git/hooks/pre-commit` 被替换为指向外部脚本的符号链接，必须自动禁用外部 Hook
        fs::remove_file(&local_pre_commit).expect("remove local pre-commit");
        platform::create_file_symlink_for_test(&external_pre_commit, &local_pre_commit)
            .expect("create symlink hook pointing outside repo");
        fs::write(repo_dir.join("f3.txt"), "three\n").expect("write f3");
        let staged_3 = crate::git::cli_writer::stage_paths(
            &handle,
            ipc::StagePathsRequest {
                repo_id: snap.repo_id.clone(),
                paths: vec!["f3.txt".to_string()],
                operation_id: "op-stage-3".to_string(),
                expected_state_version: commit_2.snapshot.state_version,
                expected_index_version: commit_2.snapshot.index_version,
            },
            None,
        )
        .await
        .expect("stage f3");
        let _commit_3 = crate::git::cli_writer::commit(
            &handle,
            ipc::CommitRequest {
                repo_id: snap.repo_id.clone(),
                subject: "feat: disable symlinked local hook in D0".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-commit-3".to_string(),
                expected_state_version: staged_3.state_version,
                expected_index_version: staged_3.index_version,
            },
            None,
            None,
        )
        .await
        .expect("symlinked hook must be disabled rather than executing external script");
        assert!(
            !external_marker.exists(),
            "symlinked hook inside .git/hooks must not execute external script in D0"
        );

        // 2. 直接核查写命令与同步命令在 D0 隔离模式下锁死非交互认证环境与受控 -c 配置，而非隔离模式保留前台交互
        let ctx = crate::repo_manager::WriteContext {
            repo_id: snap.repo_id.clone(),
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: handle.is_linked_worktree(),
            operation_id: "op-inspect-d0".to_string(),
            base_state_version: 1,
            base_index_version: 1,
            env_state: iso_env_fix.clone(),
            git_env_overrides: iso.git_env_overrides(),
            cancel: None,
        };
        let iso_runner = ProcessRunner::new(iso_env_fix.clone());
        let write_cmd = crate::git::cli_writer::build_write_git_command_with_auth_and_envs_for_test(
            &iso_runner,
            &ctx,
            &[OsString::from("commit")],
            true,
            AuthMode::ForegroundInteractive,
            &[
                (
                    OsString::from("GIT_ASKPASS"),
                    OsString::from("/host/askpass"),
                ),
                (
                    OsString::from("GIT_SSH_COMMAND"),
                    OsString::from("ssh -i /host/key"),
                ),
            ],
        )
        .expect("build isolated write cmd");
        let sync_cmd = crate::git::cli_writer::build_sync_git_command_for_test(
            &iso_runner,
            &ctx,
            &[OsString::from("fetch")],
            ipc::SyncAuthMode::ForegroundInteractive,
            true,
            &[(
                OsString::from("GIT_ASKPASS"),
                OsString::from("/host/askpass"),
            )],
        )
        .expect("build isolated sync cmd");

        for cmd in [&write_cmd, &sync_cmd] {
            let envs: HashMap<OsString, Option<OsString>> = cmd
                .get_envs()
                .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
                .collect();
            assert_eq!(
                envs.get(OsStr::new("GIT_TERMINAL_PROMPT")),
                Some(&Some(OsString::from("0")))
            );
            assert_eq!(
                envs.get(OsStr::new("GCM_INTERACTIVE")),
                Some(&Some(OsString::from("never")))
            );
            assert_eq!(
                envs.get(OsStr::new("GIT_ASKPASS")),
                Some(&Some(OsString::from("")))
            );
            assert_eq!(
                envs.get(OsStr::new("SSH_ASKPASS")),
                Some(&Some(OsString::from("")))
            );
            assert_eq!(
                envs.get(OsStr::new("SSH_ASKPASS_REQUIRE")),
                Some(&Some(OsString::from("never")))
            );
            assert_eq!(
                envs.get(OsStr::new("GIT_SSH_COMMAND")),
                Some(&Some(OsString::from("ssh -o BatchMode=yes")))
            );
            assert_eq!(envs.get(OsStr::new("SSH_AUTH_SOCK")), Some(&None));

            let args: Vec<String> = cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(args.iter().any(|a| a == "core.askPass="));
            assert!(args.iter().any(|a| a == "credential.helper="));
            assert!(args.iter().any(|a| a == "core.fsmonitor=false"));
            assert!(args.iter().any(|a| a.starts_with("core.hooksPath=")));
        }

        // 非隔离模式对照：ForegroundInteractive 保持原有前台交互策略（不强加 core.hooksPath / GIT_TERMINAL_PROMPT=0）
        let prod_env_fix = EnvFixState::new();
        let prod_runner = ProcessRunner::new(prod_env_fix);
        let prod_sync_cmd = crate::git::cli_writer::build_sync_git_command_for_test(
            &prod_runner,
            &ctx,
            &[OsString::from("fetch")],
            ipc::SyncAuthMode::ForegroundInteractive,
            true,
            &[(
                OsString::from("GIT_ASKPASS"),
                OsString::from("/prod/askpass"),
            )],
        )
        .expect("build prod sync cmd");
        let prod_envs: HashMap<OsString, Option<OsString>> = prod_sync_cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            prod_envs.get(OsStr::new("GIT_ASKPASS")),
            Some(&Some(OsString::from("/prod/askpass")))
        );
        assert_ne!(
            prod_envs.get(OsStr::new("GIT_TERMINAL_PROMPT")),
            Some(&Some(OsString::from("0")))
        );
        let prod_args: Vec<String> = prod_sync_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!prod_args.iter().any(|a| a.starts_with("core.hooksPath=")));

        let _ = iso_state.close_repo(&snap.repo_id).await;
    });
}

#[test]
fn non_isolated_mode_preserves_baseline_json_symlink_and_hardlink_behavior_while_isolated_rejects_them(
) {
    use crate::ai::keychain::{KeychainBackend, KeychainBackendError};

    // 纯内存测试凭据后端（避免触碰真实 OS 钥匙串，专注验证三份 JSON 文件读写路径差异）
    struct DummyMemoryBackend;
    impl KeychainBackend for DummyMemoryBackend {
        fn set_secret(
            &self,
            _service: &str,
            _account: &str,
            _secret: &SecretString,
        ) -> Result<(), KeychainBackendError> {
            Ok(())
        }
        fn get_secret(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<SecretString, KeychainBackendError> {
            Err(KeychainBackendError::NotFound)
        }
        fn delete_secret(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<(), KeychainBackendError> {
            Ok(())
        }
    }

    // 前提：当前处于未设置 TURRET_ISOLATED_DATA_DIR 的非隔离生产模式
    assert_eq!(
        get_initialized_isolated_runtime().expect("unset isolated runtime"),
        None
    );

    let tmp = ExclusiveTempDir::new("turret-p2-01-json-parity").expect("create temp dir");
    let source_dir = tmp.path().join("external-json-sources");
    fs::create_dir_all(&source_dir).expect("create external sources dir");

    let expected_fp = "https://prod-symlink.example.test/v1/chat/completions";
    let src_bookmarks = source_dir.join("bookmarks.json");
    let src_layout = source_dir.join(LAYOUT_STORE_FILE_NAME);
    let src_meta = source_dir.join(KEYCHAIN_METADATA_FILE_NAME);

    let bookmarks_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": 1,
        "folders": [
            {
                "id": "folder-prod-symlink",
                "name": "Prod Symlink Folder",
                "parentId": null,
                "sortOrder": 0
            }
        ],
        "bookmarks": [],
        "recents": []
    }))
    .expect("serialize bookmarks fixture");

    let mut custom_layout = ipc::LayoutSnapshot::default_main();
    custom_layout.width = 1444;
    custom_layout.sidebar_width = 288;
    custom_layout.right_panel_width = 366;
    custom_layout.working_copy_composer_ratio = 0.42;
    let layout_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "version": 1,
        "entries": {
            "main::__global__": custom_layout
        },
        "writeSequences": {},
        "writeEpochs": {},
        "writerIds": {}
    }))
    .expect("serialize layout fixture");

    let meta_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "version": 1,
        "services": {
            crate::ai::keychain::KEYCHAIN_SERVICE: {
                "default": {
                    "configured": true,
                    "boundEndpointFingerprint": expected_fp
                }
            }
        }
    }))
    .expect("serialize metadata fixture");

    fs::write(&src_bookmarks, &bookmarks_bytes).expect("write source bookmarks");
    fs::write(&src_layout, &layout_bytes).expect("write source layout");
    fs::write(&src_meta, &meta_bytes).expect("write source meta");

    // 1. 非隔离生产模式：三份符号链接 JSON 必须 100% 沿用基线可读语义
    let prod_symlink_dir = tmp.path().join("prod-app-data-symlink");
    fs::create_dir_all(&prod_symlink_dir).expect("create prod symlink app-data");
    platform::create_file_symlink_for_test(
        &src_bookmarks,
        &prod_symlink_dir.join("bookmarks.json"),
    )
    .expect("create symlink bookmarks.json");
    platform::create_file_symlink_for_test(
        &src_layout,
        &prod_symlink_dir.join(LAYOUT_STORE_FILE_NAME),
    )
    .expect("create symlink layout-store.json");
    platform::create_file_symlink_for_test(
        &src_meta,
        &prod_symlink_dir.join(KEYCHAIN_METADATA_FILE_NAME),
    )
    .expect("create symlink ai-secret-metadata.json");

    let prod_repo_mgr = crate::repo_manager::RepoManager::with_data_dir(&prod_symlink_dir);
    let prod_bm = prod_repo_mgr
        .list_bookmarks()
        .expect("non-isolated mode must read symlinked bookmarks.json");
    assert_eq!(prod_bm.folders.len(), 1);
    assert_eq!(prod_bm.folders[0].name, "Prod Symlink Folder");

    let prod_layout = layout_load_in_dir(&prod_symlink_dir, None, ipc::WindowKind::Main)
        .expect("non-isolated mode must read symlinked layout-store.json");
    assert_eq!(prod_layout.width, 1444);
    assert_eq!(prod_layout.sidebar_width, 288);
    assert_eq!(prod_layout.right_panel_width, 366);

    let prod_kc =
        KeychainManager::with_backend(Arc::new(DummyMemoryBackend), DEFAULT_SECRET_CACHE_TTL);
    prod_kc
        .configure_metadata_dir(&prod_symlink_dir)
        .expect("non-isolated mode must read symlinked ai-secret-metadata.json");
    assert!(prod_kc.is_configured("default").unwrap());
    assert_eq!(
        prod_kc.bound_endpoint_fingerprint("default").unwrap(),
        Some(expected_fp.to_string())
    );

    // 2. 非隔离生产模式：多硬链接（nlink > 1）三份 JSON 同样保持基线可读与可原子替换写入
    let prod_hardlink_dir = tmp.path().join("prod-app-data-hardlink");
    fs::create_dir_all(&prod_hardlink_dir).expect("create prod hardlink app-data");
    fs::hard_link(&src_bookmarks, prod_hardlink_dir.join("bookmarks.json"))
        .expect("create hardlink bookmarks.json");
    fs::hard_link(&src_layout, prod_hardlink_dir.join(LAYOUT_STORE_FILE_NAME))
        .expect("create hardlink layout-store.json");
    fs::hard_link(
        &src_meta,
        prod_hardlink_dir.join(KEYCHAIN_METADATA_FILE_NAME),
    )
    .expect("create hardlink ai-secret-metadata.json");

    let prod_hl_repo_mgr = crate::repo_manager::RepoManager::with_data_dir(&prod_hardlink_dir);
    let hl_bm = prod_hl_repo_mgr
        .list_bookmarks()
        .expect("non-isolated mode must read multi-hardlinked bookmarks.json");
    assert_eq!(hl_bm.folders[0].name, "Prod Symlink Folder");
    let updated_bm = prod_hl_repo_mgr
        .mutate_bookmarks(ipc::BookmarkMutationRequest::CreateFolder {
            name: "Added In Prod".to_string(),
            parent_id: None,
        })
        .expect("non-isolated mode must allow baseline atomic write over multi-hardlinked bookmarks.json");
    assert_eq!(updated_bm.folders.len(), 2);

    let hl_layout = layout_load_in_dir(&prod_hardlink_dir, None, ipc::WindowKind::Main)
        .expect("non-isolated mode must read multi-hardlinked layout-store.json");
    assert_eq!(hl_layout.width, 1444);
    let mut updated_layout = hl_layout;
    updated_layout.width = 1520;
    layout_save_in_dir(&prod_hardlink_dir, updated_layout)
        .expect("non-isolated mode must allow baseline atomic write over multi-hardlinked layout-store.json");
    assert_eq!(
        layout_load_in_dir(&prod_hardlink_dir, None, ipc::WindowKind::Main)
            .expect("reload updated prod layout")
            .width,
        1520
    );

    let prod_hl_kc =
        KeychainManager::with_backend(Arc::new(DummyMemoryBackend), DEFAULT_SECRET_CACHE_TTL);
    prod_hl_kc
        .configure_metadata_dir(&prod_hardlink_dir)
        .expect("non-isolated mode must read multi-hardlinked ai-secret-metadata.json");
    assert_eq!(
        prod_hl_kc.bound_endpoint_fingerprint("default").unwrap(),
        Some(expected_fp.to_string())
    );
    prod_hl_kc
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-prod-hardlink-write"),
            "https://prod-updated.example.test/v1",
        )
        .expect("non-isolated mode must allow baseline atomic write over multi-hardlinked ai-secret-metadata.json");

    // 3. 隔离模式对照：激活隔离运行时后，三份符号链接与多硬链接 JSON 必须全部严格拒绝逃逸
    let iso_root = tmp.path().join("iso-root");
    let iso = prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
        .expect("prepare isolated runtime")
        .expect("Some iso");

    let iso_bm_path = iso.app_data_dir.join("bookmarks.json");
    let iso_layout_path = iso.app_data_dir.join(LAYOUT_STORE_FILE_NAME);
    let iso_meta_path = iso.app_data_dir.join(KEYCHAIN_METADATA_FILE_NAME);

    {
        let _iso_guard = ScopedTestIsolatedRuntimeGuard::install(Arc::new(iso.clone()));

        // 3a. 隔离模式符号链接读取全部拒绝
        platform::create_file_symlink_for_test(&src_bookmarks, &iso_bm_path)
            .expect("create iso symlink bookmarks");
        platform::create_file_symlink_for_test(&src_layout, &iso_layout_path)
            .expect("create iso symlink layout");
        platform::create_file_symlink_for_test(&src_meta, &iso_meta_path)
            .expect("create iso symlink meta");

        let iso_repo_mgr = crate::repo_manager::RepoManager::with_data_dir(&iso.app_data_dir);
        assert!(
            iso_repo_mgr.list_bookmarks().is_err(),
            "isolated mode must reject symlinked bookmarks.json"
        );
        assert!(
            layout_load_in_dir(&iso.app_data_dir, None, ipc::WindowKind::Main).is_err(),
            "isolated mode must reject symlinked layout-store.json"
        );
        let iso_kc_sym =
            KeychainManager::with_backend(Arc::new(DummyMemoryBackend), DEFAULT_SECRET_CACHE_TTL);
        assert!(
            iso_kc_sym
                .configure_metadata_dir(&iso.app_data_dir)
                .is_err(),
            "isolated mode must reject symlinked ai-secret-metadata.json"
        );
        assert!(!iso_kc_sym.is_configured("default").unwrap());

        fs::remove_file(&iso_bm_path).expect("remove iso symlink bookmarks");
        fs::remove_file(&iso_layout_path).expect("remove iso symlink layout");
        fs::remove_file(&iso_meta_path).expect("remove iso symlink meta");

        // 3b. 隔离模式多硬链接读取全部拒绝
        fs::hard_link(&src_bookmarks, &iso_bm_path).expect("create iso hardlink bookmarks");
        fs::hard_link(&src_layout, &iso_layout_path).expect("create iso hardlink layout");
        fs::hard_link(&src_meta, &iso_meta_path).expect("create iso hardlink meta");

        assert!(
            iso_repo_mgr.list_bookmarks().is_err(),
            "isolated mode must reject multi-hardlinked bookmarks.json"
        );
        assert!(
            layout_load_in_dir(&iso.app_data_dir, None, ipc::WindowKind::Main).is_err(),
            "isolated mode must reject multi-hardlinked layout-store.json"
        );
        let iso_kc_hl =
            KeychainManager::with_backend(Arc::new(DummyMemoryBackend), DEFAULT_SECRET_CACHE_TTL);
        assert!(
            iso_kc_hl.configure_metadata_dir(&iso.app_data_dir).is_err(),
            "isolated mode must reject multi-hardlinked ai-secret-metadata.json"
        );
        assert!(!iso_kc_hl.is_configured("default").unwrap());
    }

    // 确认隔离区外三份源 JSON 字节始终完整未受修改
    assert_eq!(
        fs::read(&src_bookmarks).expect("src bookmarks"),
        bookmarks_bytes
    );
    assert_eq!(fs::read(&src_layout).expect("src layout"), layout_bytes);
    assert_eq!(fs::read(&src_meta).expect("src meta"), meta_bytes);
}
