//! F2b（冲突文件外部编辑器打开）后端集成与安全边界测试套件
//!
//! 约束：
//! - 严禁新增任何平台 `#[cfg]` 分支；
//! - 严禁使用 Tokio 宏（统一使用 `tokio::runtime::Builder`）；
//! - 全部外部编辑器打开测试均通过 `repo_open_in_editor_with_launcher` 注入模拟启动器，绝不触发真实系统编辑器弹窗；
//! - 全部仓库与 AppState 均在独立 `ExclusiveTempDir` 中隔离创建，绝不触碰当前仓库与真实应用数据目录。

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use turret_lib::commands::{
    launch_editor_with_spec, repo_open_in_editor_with_launcher, resolve_safe_editor_target_path,
    EditorLaunchOutcome,
};
use turret_lib::env_fix::EnvFixState;
use turret_lib::git::reader::encode_repo_path_bytes;
use turret_lib::ipc::{AppErrorCode, OpenInEditorRequest, OpenInEditorResult};
use turret_lib::platform::{
    build_editor_launch_spec_for_target, create_dir_reparse_or_symlink_for_test,
    create_file_symlink_for_test, create_special_nonregular_entry_for_test, current_platform,
    remove_special_nonregular_entry_for_test, resolve_editor_launch_spec_for_target,
    set_executable_permissions, strip_inherited_git_env, EditorLaunchSpec, ExclusiveTempDir,
    PlatformTarget, LINUX_SAFE_TEXT_EDITORS,
};
use turret_lib::{dispatch_ipc_smoke_in_state, AppState, REGISTERED_IPC_COMMANDS};

const IPC_COMMANDS_FIXTURE: &str = include_str!("../../tests/fixtures/contracts/ipc-commands.json");

/// 构造无宏单线程 Tokio 运行时
fn build_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("构建测试用 Tokio 运行时失败")
}

/// 在隔离临时目录内运行受控 Git 命令，彻底阻断宿主环境与全局配置污染
fn run_isolated_git(iso_root: &Path, cwd: &Path, args: &[&str]) {
    let home = iso_root.join("home");
    let xdg = iso_root.join("xdg");
    let global_cfg = iso_root.join("global.gitconfig");
    let system_cfg = iso_root.join("system.gitconfig");
    let _ = fs::create_dir_all(&home);
    let _ = fs::create_dir_all(&xdg);
    if !global_cfg.exists() {
        let _ = fs::write(&global_cfg, b"");
    }
    if !system_cfg.exists() {
        let _ = fs::write(&system_cfg, b"");
    }

    let env_state = EnvFixState::new();
    let program = env_state.resolve_git_program(None);
    let mut cmd = Command::new(program);
    strip_inherited_git_env(&mut cmd);
    cmd.current_dir(cwd)
        .args(args)
        .env("PATH", env_state.merged_path_env())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .env("GIT_CONFIG_GLOBAL", &global_cfg)
        .env("GIT_CONFIG_SYSTEM", &system_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_AUTHOR_NAME", "Turret F2b Test")
        .env("GIT_AUTHOR_EMAIL", "f2b@turret.local")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Turret F2b Test")
        .env("GIT_COMMITTER_EMAIL", "f2b@turret.local")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");

    let output = cmd.output().expect("执行隔离 git 命令失败");
    assert!(
        output.status.success(),
        "隔离 git {args:?} 执行失败: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// 初始化最小可用隔离 Git 仓库，返回工作区路径与 `.git` 目录路径
fn create_isolated_git_repo(tmp: &ExclusiveTempDir, name: &str) -> (PathBuf, PathBuf) {
    let repo_dir = tmp.path().join(name);
    fs::create_dir_all(&repo_dir).expect("创建临时仓库目录失败");
    run_isolated_git(tmp.path(), &repo_dir, &["init", "-b", "main"]);
    run_isolated_git(
        tmp.path(),
        &repo_dir,
        &["config", "user.name", "Turret F2b Test"],
    );
    run_isolated_git(
        tmp.path(),
        &repo_dir,
        &["config", "user.email", "f2b@turret.local"],
    );
    run_isolated_git(
        tmp.path(),
        &repo_dir,
        &["config", "commit.gpgsign", "false"],
    );
    fs::write(repo_dir.join("README.md"), "# F2b Test\n").expect("写入 README.md 失败");
    run_isolated_git(tmp.path(), &repo_dir, &["add", "README.md"]);
    run_isolated_git(tmp.path(), &repo_dir, &["commit", "-m", "init"]);
    let git_dir = repo_dir.join(".git");
    (repo_dir, git_dir)
}

#[test]
fn f2b_ipc_registry_contains_36_commands_with_zero_bidirectional_diff() {
    let doc: serde_json::Value =
        serde_json::from_str(IPC_COMMANDS_FIXTURE).expect("解析 ipc-commands.json 失败");
    let commands = doc["commands"].as_array().expect("commands 必须为数组");
    assert_eq!(commands.len(), 36);
    assert_eq!(REGISTERED_IPC_COMMANDS.len(), 36);

    let fixture_names: BTreeSet<&str> = commands
        .iter()
        .map(|entry| entry["name"].as_str().expect("命令名称必须为字符串"))
        .collect();
    let rust_names: BTreeSet<&str> = REGISTERED_IPC_COMMANDS.iter().copied().collect();
    assert_eq!(fixture_names, rust_names);

    let editor_entry = commands
        .iter()
        .find(|entry| entry["name"].as_str() == Some("repo_open_in_editor"))
        .expect("ipc-commands.json 必须包含 repo_open_in_editor");
    assert_eq!(editor_entry["argKeys"], serde_json::json!(["request"]));
    assert_eq!(
        editor_entry["implementedInWave"],
        serde_json::json!("11B.2")
    );

    // 校验 OpenInEditorRequest / OpenInEditorResult 的 camelCase 与 deny_unknown_fields 约束
    let req_json = serde_json::json!({
        "repoId": "repo-1",
        "path": " lead space /中文 .txt "
    });
    let parsed_req: OpenInEditorRequest =
        serde_json::from_value(req_json).expect("合法 OpenInEditorRequest 反序列化失败");
    assert_eq!(parsed_req.repo_id, "repo-1");
    assert_eq!(parsed_req.path, " lead space /中文 .txt ");

    let unknown_field_req = serde_json::json!({
        "repoId": "repo-1",
        "path": "a.txt",
        "extra": true
    });
    assert!(
        serde_json::from_value::<OpenInEditorRequest>(unknown_field_req).is_err(),
        "OpenInEditorRequest 必须拒绝未知字段"
    );

    let res = OpenInEditorResult {
        repo_id: "repo-1".to_string(),
        path: " a.txt ".to_string(),
        opened: true,
    };
    let res_val = serde_json::to_value(&res).expect("序列化 OpenInEditorResult 失败");
    assert_eq!(
        res_val,
        serde_json::json!({
            "repoId": "repo-1",
            "path": " a.txt ",
            "opened": true
        })
    );
}

#[test]
fn f2b_platform_editor_launch_specs_are_shell_free_and_handle_verbatim_linux_fast_fail() {
    let target = Path::new("/tmp/turret/repo/conflict.sh");

    let mac = build_editor_launch_spec_for_target(PlatformTarget::MacOs, target)
        .expect("macOS 启动规格构造失败");
    assert_eq!(mac.program, "open");
    assert_eq!(
        mac.args,
        vec![
            OsString::from("-t"),
            OsString::from("--"),
            OsString::from("/tmp/turret/repo/conflict.sh"),
        ]
    );
    assert!(mac.wait_for_exit);

    // Windows 必须将 fs::canonicalize 产出的 \\?\ 与 \\?\UNC\ Verbatim 路径规范化为常规 Win32 路径
    let win_drive = build_editor_launch_spec_for_target(
        PlatformTarget::Windows,
        Path::new(r"\\?\C:\repo\conflict.ps1"),
    )
    .expect("Windows Verbatim 盘符路径规范化失败");
    assert_eq!(win_drive.program, "notepad.exe");
    assert_eq!(
        win_drive.args,
        vec![OsString::from(r"C:\repo\conflict.ps1")]
    );
    assert!(!win_drive.wait_for_exit);

    let win_unc = build_editor_launch_spec_for_target(
        PlatformTarget::Windows,
        Path::new(r"\\?\UNC\fileserver\share\repo\conflict.ts"),
    )
    .expect("Windows Verbatim UNC 路径规范化失败");
    assert_eq!(win_unc.program, "notepad.exe");
    assert_eq!(
        win_unc.args,
        vec![OsString::from(r"\\fileserver\share\repo\conflict.ts")]
    );

    // 超长 Verbatim 路径（>= 260 UTF-16 码元）保留 \\?\ 前缀以维护长路径边界
    let long_verbatim = format!(r"\\?\C:\{}\conflict.ts", "d".repeat(264));
    let win_long =
        build_editor_launch_spec_for_target(PlatformTarget::Windows, Path::new(&long_verbatim))
            .expect("Windows 超长 Verbatim 路径应保留扩展前缀");
    assert_eq!(win_long.args, vec![OsString::from(&long_verbatim)]);

    // Windows 拒绝尾随空格、尾随点、保留设备名与非法设备命名空间
    for unsafe_win in [
        r"\\?\C:\repo\conflict.txt ",
        r"\\?\C:\repo\conflict.txt.",
        r"\\?\C:\repo\CON.txt",
        r"\\?\C:\repo\NUL",
        r"\\?\Volume{01234567}\conflict.txt",
        r"\\.\PhysicalDrive0",
    ] {
        assert!(
            build_editor_launch_spec_for_target(PlatformTarget::Windows, Path::new(unsafe_win))
                .is_err(),
            "不安全的 Windows 路径 '{unsafe_win}' 必须被拒绝"
        );
    }

    // Linux 严禁使用通用 xdg-open，必须使用白名单纯文本编辑器并附带 `--` 选项终止符
    let linux = build_editor_launch_spec_for_target(PlatformTarget::Linux, target)
        .expect("Linux 启动规格构造失败");
    assert_ne!(linux.program, "xdg-open");
    assert!(LINUX_SAFE_TEXT_EDITORS.contains(&linux.program.as_str()));
    assert_eq!(
        linux.args,
        vec![
            OsString::from("--"),
            OsString::from("/tmp/turret/repo/conflict.sh"),
        ]
    );
    assert!(!linux.wait_for_exit);

    // Linux 解析器按 PATH 仅采信白名单纯文本编辑器，绝不接受 xdg-open 或 Shell 注入
    let tmp_bin = ExclusiveTempDir::new("turret-f2b-linux-bin").expect("创建临时 PATH 目录失败");
    let fake_gedit = tmp_bin.path().join("gedit");
    fs::write(&fake_gedit, b"#!/bin/sh\nexit 0\n").expect("写入模拟 gedit 失败");
    set_executable_permissions(&fake_gedit).expect("设置可执行权限失败");
    let resolved_linux = resolve_editor_launch_spec_for_target(
        PlatformTarget::Linux,
        target,
        Some(tmp_bin.path().as_os_str()),
        Some("xdg-open"),
    )
    .expect("Linux 解析器应忽略 xdg-open 并选择已安装白名单文本编辑器");
    assert_eq!(resolved_linux.program, "gedit");
    assert_eq!(
        resolved_linux.args,
        vec![
            OsString::from("--"),
            OsString::from("/tmp/turret/repo/conflict.sh"),
        ]
    );

    // 三端均必须拒绝非绝对路径（防 `-` 开头选项注入）
    for bad_rel in ["-rf", "--help", "relative/conflict.txt", ""] {
        for platform_target in [
            PlatformTarget::MacOs,
            PlatformTarget::Windows,
            PlatformTarget::Linux,
        ] {
            assert!(
                build_editor_launch_spec_for_target(platform_target, Path::new(bad_rel)).is_err(),
                "非绝对路径 '{bad_rel}' 在 {platform_target:?} 下必须被拒绝"
            );
        }
    }

    // 真实无窗口进程验证：wait_for_exit=false 脱离模式下，子进程快速非零退出必须返回 NonZeroExit，绝不误报 Launched
    let rt = build_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();
        let git_program = env_state.resolve_git_program(None);
        let fast_fail_spec = EditorLaunchSpec {
            program: git_program,
            args: vec![OsString::from("--turret-f2b-invalid-flag-no-gui")],
            wait_for_exit: false,
        };
        let outcome = launch_editor_with_spec(env_state, fast_fail_spec).await;
        match outcome {
            EditorLaunchOutcome::NonZeroExit { exit_code, .. } => {
                assert_ne!(exit_code, Some(0), "快速非零退出不应报告退出码 0");
            }
            other => panic!("快速非零退出必须捕获为 NonZeroExit，绝不可误报成功，实际: {other:?}"),
        }
    });
}

#[test]
fn f2b_path_security_rejects_traversal_symlinks_git_dir_special_files_and_accepts_valid_names() {
    let tmp = ExclusiveTempDir::new("turret-f2b-security").expect("创建独立临时根目录失败");
    let (repo_dir, git_dir) = create_isolated_git_repo(&tmp, "repo");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&outside_dir).expect("创建仓外目录失败");
    let outside_secret = outside_dir.join("secret.txt");
    fs::write(&outside_secret, "TOP SECRET\n").expect("写入仓外哨兵文件失败");

    // 1. 合法文件：普通文件、带空格、中文非 ASCII、前导/尾随空格、- 开头、gitraw: 纯空格与字面转义
    let sub_dir = repo_dir.join("src").join("中文 目录");
    fs::create_dir_all(&sub_dir).expect("创建子目录失败");
    let valid_cases = [
        "README.md",
        "src/中文 目录/冲突 文件.txt",
        " leading-space.txt",
        "trailing-space.txt ",
        "  both-spaces  .txt",
        "-dash-prefixed.txt",
    ];
    for rel in valid_cases {
        let full = repo_dir.join(rel);
        if !full.exists() {
            fs::write(&full, "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> feat\n")
                .expect("写入合法测试文件失败");
        }
        let resolved = resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, rel)
            .unwrap_or_else(|err| panic!("合法路径 '{rel}' 应通过校验，却失败: {err}"));
        assert_eq!(
            resolved,
            fs::canonicalize(&full).expect("规范化合法文件失败"),
            "合法路径 '{rel}' 不得被静默裁剪或改写"
        );
    }

    // 1b. 全仓统一的 gitraw: / gitraw:lit: 编码路径与 POSIX 字面反斜杠冲突文件（非 Windows）
    if current_platform() != PlatformTarget::Windows {
        let space_only_file = repo_dir.join(" ");
        fs::write(&space_only_file, "space conflict\n").expect("写入纯空格文件失败");
        let encoded_space = encode_repo_path_bytes(b" ");
        assert_eq!(encoded_space, "gitraw:20");
        let resolved_space =
            resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, &encoded_space)
                .expect("gitraw:20 纯空格冲突文件应成功解码并解析");
        assert_eq!(
            resolved_space,
            fs::canonicalize(&space_only_file).expect("规范化纯空格文件失败")
        );

        let lit_file = repo_dir.join("gitraw:conflict.txt");
        fs::write(&lit_file, "lit conflict\n").expect("写入字面 gitraw: 文件失败");
        let encoded_lit = encode_repo_path_bytes(b"gitraw:conflict.txt");
        assert_eq!(encoded_lit, "gitraw:lit:gitraw:conflict.txt");
        let resolved_lit =
            resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, &encoded_lit)
                .expect("gitraw:lit: 转义文件应成功解码并解析");
        assert_eq!(
            resolved_lit,
            fs::canonicalize(&lit_file).expect("规范化 gitraw: 文件失败")
        );

        for posix_backslash in [r"doc\\conflict.md", r"foo\", r"a\b.txt"] {
            let bs_full = repo_dir.join(posix_backslash);
            fs::write(&bs_full, "backslash conflict\n").expect("写入 POSIX 反斜杠文件失败");
            let resolved_bs =
                resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, posix_backslash)
                    .unwrap_or_else(|err| {
                        panic!("POSIX 合法含反斜杠冲突文件 '{posix_backslash}' 不得被误杀: {err}")
                    });
            assert_eq!(
                resolved_bs,
                fs::canonicalize(&bs_full).expect("规范化反斜杠文件失败")
            );
        }
    }

    // 2. 仓内合法符号链接（指向同仓库普通文件）应解析为仓内规范路径并通过
    let inside_link = repo_dir.join("inside-link.txt");
    create_file_symlink_for_test(&repo_dir.join("README.md"), &inside_link)
        .expect("创建仓内符号链接失败");
    let resolved_inside =
        resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, "inside-link.txt")
            .expect("指向仓内普通文件的符号链接应允许解析");
    assert_eq!(
        resolved_inside,
        fs::canonicalize(repo_dir.join("README.md")).expect("规范化 README.md")
    );

    // 3. 拒绝全部非法路径输入（空、NUL、控制字符、绝对路径、盘符、UNC、.. / . / 反斜杠穿越、.git 变体、畸形与恶意 gitraw）
    let invalid_inputs = [
        "",
        "a\0b.txt",
        "a\nb.txt",
        "a\rb.txt",
        "a\tb.txt",
        "a\x1fb.txt",
        "a\x7fb.txt",
        "/etc/passwd",
        "\\etc\\passwd",
        "\\\\server\\share\\file.txt",
        "C:\\Windows\\win.ini",
        "C:/Windows/win.ini",
        "D:relative.txt",
        "../outside/secret.txt",
        "src/../../outside/secret.txt",
        "..\\outside\\secret.txt",
        "src\\..\\..\\outside\\secret.txt",
        "./README.md",
        "src/./file.txt",
        "src//README.md",
        "src/",
        ".git",
        ".git/config",
        ".GIT/HEAD",
        "src/.GiT/config",
        ".git\\config",
        "src/GIT~1/config",
        ".git./config",
        "gitraw:",
        "gitraw:lit:",
        "gitraw:zz",
        "gitraw:123",
        "gitraw:610062",
        "gitraw:610a62",
        "gitraw:2e2e2f736563726574",
        "gitraw:2e6769742f636f6e666967",
    ];
    for bad in invalid_inputs {
        let err = resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, bad)
            .expect_err(&format!("非法路径 '{bad:?}' 必须被拒绝"));
        assert_eq!(
            err.code,
            AppErrorCode::InvalidInput,
            "非法路径 '{bad:?}' 应返回 InvalidInput，实际: {err:?}"
        );
        assert!(!err.retryable, "安全拒绝不应标记为可重试");
    }

    // 4. 拒绝目录
    let dir_err = resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, "src")
        .expect_err("目录路径必须被拒绝");
    assert_eq!(dir_err.code, AppErrorCode::InvalidInput);
    assert!(dir_err.message.contains("目录"));

    // 5. 不存在的文件（如冲突删除场景）返回清晰中文 IoError 且允许重试
    let missing_err =
        resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, "deleted-in-conflict.txt")
            .expect_err("不存在的文件必须返回明确错误");
    assert_eq!(missing_err.code, AppErrorCode::IoError);
    assert!(missing_err.retryable);
    assert!(
        missing_err
            .message
            .contains("文件在工作区中不存在，无法用外部编辑器打开"),
        "缺失文件错误提示应为明确中文: {}",
        missing_err.message
    );

    // 6. 坏符号链接必须与普通缺失文件严格区分，返回 InvalidInput
    let broken_link = repo_dir.join("broken-link.txt");
    create_file_symlink_for_test(&repo_dir.join("never-existed.txt"), &broken_link)
        .expect("创建坏符号链接失败");
    let broken_err =
        resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, "broken-link.txt")
            .expect_err("坏符号链接必须被拒绝");
    assert_eq!(broken_err.code, AppErrorCode::InvalidInput);
    assert!(
        broken_err.message.contains("失效的符号链接"),
        "坏符号链接提示应区分于普通缺失文件: {}",
        broken_err.message
    );

    // 7. 指向仓外文件的符号链接逃逸必须被彻底阻断
    let escape_file_link = repo_dir.join("escape-file.txt");
    create_file_symlink_for_test(&outside_secret, &escape_file_link)
        .expect("创建仓外文件符号链接失败");
    let escape_file_err =
        resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, "escape-file.txt")
            .expect_err("指向仓外文件的符号链接必须被拒绝");
    assert_eq!(escape_file_err.code, AppErrorCode::InvalidInput);
    assert!(escape_file_err.message.contains("仓库工作区之外"));

    // 8. 父目录符号链接（不论指向仓外还是仓内）均必须前置无跟随阻断
    let escape_dir_link = repo_dir.join("escape-dir");
    create_dir_reparse_or_symlink_for_test(&outside_dir, &escape_dir_link)
        .expect("创建仓外目录符号链接失败");
    let escape_dir_err =
        resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, "escape-dir/secret.txt")
            .expect_err("经由仓外目录符号链接逃逸必须被拒绝");
    assert_eq!(escape_dir_err.code, AppErrorCode::InvalidInput);
    assert!(escape_dir_err.message.contains("符号链接目录"));

    let inside_dir_link = repo_dir.join("inside-dir-link");
    create_dir_reparse_or_symlink_for_test(&repo_dir.join("src"), &inside_dir_link)
        .expect("创建仓内父目录符号链接失败");
    let inside_dir_err = resolve_safe_editor_target_path(
        &repo_dir,
        &git_dir,
        &git_dir,
        "inside-dir-link/中文 目录/冲突 文件.txt",
    )
    .expect_err("仓内父目录符号链接穿越也必须前置阻断");
    assert_eq!(inside_dir_err.code, AppErrorCode::InvalidInput);
    assert!(inside_dir_err.message.contains("符号链接目录"));

    // 9. 经由符号链接越权指向 `.git/config` 必须被阻断
    let git_config_link = repo_dir.join("sneaky-config.txt");
    create_file_symlink_for_test(&git_dir.join("config"), &git_config_link)
        .expect("创建指向 .git/config 的符号链接失败");
    let git_escape_err =
        resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, "sneaky-config.txt")
            .expect_err("指向 .git/config 的符号链接必须被拒绝");
    assert_eq!(git_escape_err.code, AppErrorCode::InvalidInput);
    assert!(git_escape_err.message.contains("Git 内部元数据目录"));

    // 10. git_dir / common_dir 规范化失败必须 fail-closed 拒绝，严禁静默放行
    let nonexistent_git_dir = tmp.path().join("missing-git-dir");
    let fail_closed_git_err =
        resolve_safe_editor_target_path(&repo_dir, &nonexistent_git_dir, &git_dir, "README.md")
            .expect_err("git_dir 无法规范化时必须 fail-closed 拒绝");
    assert_eq!(fail_closed_git_err.code, AppErrorCode::IoError);

    let fail_closed_common_err =
        resolve_safe_editor_target_path(&repo_dir, &git_dir, &nonexistent_git_dir, "README.md")
            .expect_err("common_dir 无法规范化时必须 fail-closed 拒绝");
    assert_eq!(fail_closed_common_err.code, AppErrorCode::IoError);

    // 11. worktree_root 为符号链接时必须直接拒绝，严禁盲目跟随
    let symlinked_root = tmp.path().join("symlinked-worktree-root");
    create_dir_reparse_or_symlink_for_test(&repo_dir, &symlinked_root)
        .expect("创建符号链接工作区根失败");
    let root_symlink_err =
        resolve_safe_editor_target_path(&symlinked_root, &git_dir, &git_dir, "README.md")
            .expect_err("符号链接工作区根必须被直接拒绝");
    assert_eq!(root_symlink_err.code, AppErrorCode::InvalidInput);
    assert!(root_symlink_err.message.contains("符号链接"));

    // 12. 拒绝非普通文件（POSIX FIFO / Windows 非普通设备条目）
    let special_entry = repo_dir.join("conflict-fifo");
    create_special_nonregular_entry_for_test(&special_entry).expect("创建特殊非普通文件失败");
    let special_result =
        resolve_safe_editor_target_path(&repo_dir, &git_dir, &git_dir, "conflict-fifo");
    let _ = remove_special_nonregular_entry_for_test(&special_entry);
    let special_err = special_result.expect_err("FIFO 等非普通文件必须被拒绝");
    assert_eq!(special_err.code, AppErrorCode::InvalidInput);
    assert!(special_err.message.contains("不是普通文件"));

    // 清理测试创建的目录符号链接，避免临时目录清理受影响
    for dir_link in [&escape_dir_link, &inside_dir_link, &symlinked_root] {
        let _ = fs::remove_file(dir_link).or_else(|_| fs::remove_dir(dir_link));
    }
}

#[test]
fn f2b_linked_worktree_submodule_and_root_replacement_security_boundaries() {
    let tmp = ExclusiveTempDir::new("turret-f2b-worktree").expect("创建独立临时根目录失败");
    let app_data_dir = tmp.path().join("app-data");
    fs::create_dir_all(&app_data_dir).expect("创建隔离 app-data 目录失败");

    // 1. 构建真实主仓 + `git worktree add` linked worktree 夹具
    let (main_repo, main_common_dir) = create_isolated_git_repo(&tmp, "main-repo");
    let linked_wt = tmp.path().join("linked-wt");
    run_isolated_git(
        tmp.path(),
        &main_repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat-wt",
            linked_wt.to_str().expect("linked_wt UTF-8"),
        ],
    );

    let wt_dot_git_file = linked_wt.join(".git");
    assert!(
        wt_dot_git_file.is_file(),
        "真实 linked worktree 的 <wt>/.git 必须为普通指针文件"
    );
    let wt_git_dir = main_common_dir.join("worktrees").join("linked-wt");
    assert!(
        wt_git_dir.is_dir(),
        "真实 linked worktree 应存在独立的 git_dir: {}",
        wt_git_dir.display()
    );
    assert!(
        wt_git_dir.join("HEAD").is_file() && main_common_dir.join("config").is_file(),
        "linked worktree 的 HEAD 与主仓 common_dir/config 必须真实存在"
    );

    // 2. 在 linked worktree 中构造子模块 `.git` gitfile、嵌套仓 `.git/config` 与多类符号链接绕过样本
    let sub_dir = linked_wt.join("submod");
    fs::create_dir_all(&sub_dir).expect("创建子模块目录失败");
    let sub_dot_git = sub_dir.join(".git");
    fs::write(&sub_dot_git, "gitdir: ../.git/modules/submod\n").expect("写入子模块 .git 文件失败");

    let nested_git_dir = linked_wt.join("vendor").join("nested").join(".git");
    fs::create_dir_all(&nested_git_dir).expect("创建嵌套仓 .git 目录失败");
    let nested_config = nested_git_dir.join("config");
    fs::write(&nested_config, "[core]\n\trepositoryformatversion = 0\n")
        .expect("写入嵌套仓 config 失败");

    let wt_src_dir = linked_wt.join("src");
    fs::create_dir_all(&wt_src_dir).expect("创建 src 目录失败");
    let normal_conflict = wt_src_dir.join("conflict.rs");
    fs::write(&normal_conflict, "fn main() {}\n").expect("写入普通冲突文件失败");

    // 符号链接攻击样本：
    // (a) 指向 `<wt>/.git`（普通文件，位于 worktree_root 内但不在 wt_git_dir / common_dir 内！）
    let link_wt_dotgit = linked_wt.join("sneaky-wt-dotgit.txt");
    create_file_symlink_for_test(&wt_dot_git_file, &link_wt_dotgit)
        .expect("创建指向 <wt>/.git 的符号链接失败");

    // (b) 指向 `<wt_git_dir>/HEAD`
    let link_wt_head = linked_wt.join("sneaky-wt-head.txt");
    create_file_symlink_for_test(&wt_git_dir.join("HEAD"), &link_wt_head)
        .expect("创建指向 <wt_git_dir>/HEAD 的符号链接失败");

    // (c) 指向 `<main_common_dir>/config`
    let link_common_cfg = linked_wt.join("sneaky-common-config.txt");
    create_file_symlink_for_test(&main_common_dir.join("config"), &link_common_cfg)
        .expect("创建指向 <main_common_dir>/config 的符号链接失败");

    // (d) 指向子模块 `submod/.git`
    let link_sub_dotgit = linked_wt.join("sneaky-submod-dotgit.txt");
    create_file_symlink_for_test(&sub_dot_git, &link_sub_dotgit)
        .expect("创建指向子模块 .git 的符号链接失败");

    // (e) 指向嵌套仓 `vendor/nested/.git/config`
    let link_nested_cfg = linked_wt.join("sneaky-nested-config.txt");
    create_file_symlink_for_test(&nested_config, &link_nested_cfg)
        .expect("创建指向嵌套仓 .git/config 的符号链接失败");

    // (f) 父目录符号链接指向嵌套 `.git` 目录与仓内普通 `src` 目录
    let link_parent_nested_git = linked_wt.join("sneaky-dir-git");
    create_dir_reparse_or_symlink_for_test(&nested_git_dir, &link_parent_nested_git)
        .expect("创建指向嵌套 .git 的父目录符号链接失败");
    let link_parent_src = linked_wt.join("sneaky-dir-src");
    create_dir_reparse_or_symlink_for_test(&wt_src_dir, &link_parent_src)
        .expect("创建指向 src 的父目录符号链接失败");

    for attack_path in [
        ".git",
        "sneaky-wt-dotgit.txt",
        "sneaky-wt-head.txt",
        "sneaky-common-config.txt",
        "submod/.git",
        "sneaky-submod-dotgit.txt",
        "vendor/nested/.git/config",
        "sneaky-nested-config.txt",
        "sneaky-dir-git/config",
        "sneaky-dir-src/conflict.rs",
    ] {
        let err =
            resolve_safe_editor_target_path(&linked_wt, &wt_git_dir, &main_common_dir, attack_path)
                .expect_err(&format!(
                    "linked worktree 绕过路径 '{attack_path}' 必须被彻底拦截"
                ));
        assert_eq!(
            err.code,
            AppErrorCode::InvalidInput,
            "绕过路径 '{attack_path}' 应返回 InvalidInput，实际: {err:?}"
        );
    }

    // 3. 验证真实 linked worktree 经 AppState + repo_open_in_editor_with_launcher 正常打开合法冲突文件与 gitraw: 编码文件
    let rt = build_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        let wt_snap = state
            .open_repo(&linked_wt)
            .await
            .expect("打开真实 linked worktree 失败");

        // 普通冲突文件通过
        let launched = Arc::new(AtomicUsize::new(0));
        let launched_ref = Arc::clone(&launched);
        let ok_wt = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: wt_snap.repo_id.clone(),
                path: "src/conflict.rs".to_string(),
            },
            move |_spec| {
                launched_ref.fetch_add(1, Ordering::SeqCst);
                async { EditorLaunchOutcome::Launched }
            },
        )
        .await
        .expect("linked worktree 中合法冲突文件应成功打开");
        assert!(ok_wt.opened);
        assert_eq!(launched.load(Ordering::SeqCst), 1);

        // `gitraw:` 编码路径在 linked worktree 中同样正常打开（非 Windows 支持纯空格文件名）
        if current_platform() != PlatformTarget::Windows {
            let space_file = linked_wt.join(" ");
            fs::write(&space_file, "wt space conflict\n")
                .expect("写入 linked worktree 纯空格文件失败");
            let gitraw_space = encode_repo_path_bytes(b" ");
            assert_eq!(gitraw_space, "gitraw:20");
            let ok_gitraw = repo_open_in_editor_with_launcher(
                &state,
                OpenInEditorRequest {
                    repo_id: wt_snap.repo_id.clone(),
                    path: gitraw_space.clone(),
                },
                |_spec| async { EditorLaunchOutcome::Launched },
            )
            .await
            .expect("gitraw:20 路径在 linked worktree 中应成功打开");
            assert_eq!(ok_gitraw.path, gitraw_space);
            assert!(ok_gitraw.opened);
        }

        // linked worktree 中通过 AppState 尝试绕过 `<wt>/.git` 也必须被拒绝且零触发 launcher
        let bypass_calls = Arc::new(AtomicUsize::new(0));
        let bypass_calls_ref = Arc::clone(&bypass_calls);
        let bypass_err = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: wt_snap.repo_id.clone(),
                path: "sneaky-wt-dotgit.txt".to_string(),
            },
            move |_spec| {
                bypass_calls_ref.fetch_add(1, Ordering::SeqCst);
                async { EditorLaunchOutcome::Launched }
            },
        )
        .await
        .expect_err("经 AppState 访问指向 <wt>/.git 的符号链接必须被拒绝");
        assert_eq!(bypass_err.code, AppErrorCode::InvalidInput);
        assert_eq!(bypass_calls.load(Ordering::SeqCst), 0);

        let _ = state.close_repo(&wt_snap.repo_id).await;

        // 4. 工作区根被替换攻击：
        // (4a) 打开独立仓库后，将其目录移走并在原路径建立指向仓外敏感目录的符号链接 -> 必须返回 StaleState 且绝不唤起 launcher
        let (victim_repo, _) = create_isolated_git_repo(&tmp, "victim-repo");
        let victim_snap = state
            .open_repo(&victim_repo)
            .await
            .expect("打开被替换试验仓库失败");

        let outside_secrets = tmp.path().join("outside-ssh");
        fs::create_dir_all(&outside_secrets).expect("创建仓外模拟敏感目录失败");
        fs::write(outside_secrets.join("config"), "Host secret\n")
            .expect("写入仓外模拟敏感文件失败");

        let parked_victim = tmp.path().join("victim-repo-parked");
        fs::rename(&victim_repo, &parked_victim).expect("移走原仓库目录失败");
        create_dir_reparse_or_symlink_for_test(&outside_secrets, &victim_repo)
            .expect("在原仓库路径创建指向仓外敏感目录的符号链接失败");

        let hijack_calls = Arc::new(AtomicUsize::new(0));
        let hijack_calls_ref = Arc::clone(&hijack_calls);
        let hijack_err = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: victim_snap.repo_id.clone(),
                path: "config".to_string(),
            },
            move |_spec| {
                hijack_calls_ref.fetch_add(1, Ordering::SeqCst);
                async { EditorLaunchOutcome::Launched }
            },
        )
        .await
        .expect_err("工作区根被替换为指向仓外的符号链接后必须立即拒绝");
        assert_eq!(hijack_err.code, AppErrorCode::StaleState);
        assert_eq!(hijack_calls.load(Ordering::SeqCst), 0);

        // 清理符号链接并测试 (4b)：原路径被替换为同名新 Git 仓库（物理 FileIdentity 漂移）-> 必须返回 StaleState
        let _ = fs::remove_file(&victim_repo).or_else(|_| fs::remove_dir(&victim_repo));
        let (_imposter_repo, _) = create_isolated_git_repo(&tmp, "victim-repo");
        let imposter_calls = Arc::new(AtomicUsize::new(0));
        let imposter_calls_ref = Arc::clone(&imposter_calls);
        let imposter_err = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: victim_snap.repo_id.clone(),
                path: "README.md".to_string(),
            },
            move |_spec| {
                imposter_calls_ref.fetch_add(1, Ordering::SeqCst);
                async { EditorLaunchOutcome::Launched }
            },
        )
        .await
        .expect_err("工作区根被替换为同名新仓库（FileIdentity 变化）后必须立即拒绝");
        assert_eq!(imposter_err.code, AppErrorCode::StaleState);
        assert_eq!(imposter_calls.load(Ordering::SeqCst), 0);

        let _ = state.close_repo(&victim_snap.repo_id).await;
    });

    for dir_link in [&link_parent_nested_git, &link_parent_src] {
        let _ = fs::remove_file(dir_link).or_else(|_| fs::remove_dir(dir_link));
    }
}

#[test]
fn f2b_open_in_editor_with_injectable_launcher_covers_success_failures_redaction_and_closed_repo() {
    let tmp = ExclusiveTempDir::new("turret-f2b-launcher").expect("创建独立临时根目录失败");
    let app_data_dir = tmp.path().join("app-data");
    fs::create_dir_all(&app_data_dir).expect("创建隔离 app-data 目录失败");
    let (repo_dir, _) = create_isolated_git_repo(&tmp, "repo");

    let spaced_rel = " conflict 冲突 .txt ";
    let spaced_full = repo_dir.join(spaced_rel);
    fs::write(
        &spaced_full,
        "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\n",
    )
    .expect("写入带首尾空白冲突文件失败");
    let canonical_spaced = fs::canonicalize(&spaced_full).expect("规范化带首尾空白文件失败");

    let rt = build_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);

        // 1. 未打开仓库直接拒绝，且绝不触发 launcher（零弹窗）
        let launcher_calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&launcher_calls);
        let unreg_err = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: "unregistered-repo".to_string(),
                path: "README.md".to_string(),
            },
            move |_spec| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                async { EditorLaunchOutcome::Launched }
            },
        )
        .await
        .expect_err("未打开仓库必须返回错误");
        assert_eq!(unreg_err.code, AppErrorCode::InvalidInput);
        assert_eq!(launcher_calls.load(Ordering::SeqCst), 0);

        // 校验非 GUI 冒烟分发入口也能正确解析 repo_open_in_editor 并在未注册仓库时于 launcher 前拦截
        let smoke_err = dispatch_ipc_smoke_in_state(
            &state,
            "repo_open_in_editor",
            serde_json::json!({
                "request": {
                    "repoId": "unregistered-smoke-repo",
                    "path": "README.md"
                }
            }),
            Some(app_data_dir.clone()),
        )
        .await
        .expect_err("未注册仓库经冒烟入口调用应返回 InvalidInput");
        assert_eq!(smoke_err.code, AppErrorCode::InvalidInput);

        // 2. 打开隔离仓库并注入模拟 launcher 验证成功路径与首尾空白路径不裁剪
        let snap = state
            .open_repo(&repo_dir)
            .await
            .expect("打开隔离测试仓库失败");
        let captured_specs: Arc<Mutex<Vec<EditorLaunchSpec>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = Arc::clone(&captured_specs);

        let ok_res = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: snap.repo_id.clone(),
                path: spaced_rel.to_string(),
            },
            move |spec| {
                captured_clone
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(spec);
                async { EditorLaunchOutcome::Launched }
            },
        )
        .await
        .expect("带首尾空白的合法冲突文件应成功唤起模拟 launcher");

        assert_eq!(ok_res.repo_id, snap.repo_id);
        assert_eq!(ok_res.path, spaced_rel);
        assert!(ok_res.opened);

        {
            let recorded = captured_specs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(recorded.len(), 1);
            let expected_spec =
                build_editor_launch_spec_for_target(current_platform(), &canonical_spaced)
                    .expect("构造期望启动规格失败");
            if current_platform() != PlatformTarget::Linux {
                assert_eq!(recorded[0], expected_spec);
            } else {
                assert!(LINUX_SAFE_TEXT_EDITORS.contains(&recorded[0].program.as_str()));
                assert_eq!(recorded[0].args, expected_spec.args);
            }
        }

        // 3. 模拟 launcher spawn 失败 + 凭据脱敏
        let spawn_err = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: snap.repo_id.clone(),
                path: "README.md".to_string(),
            },
            |_spec| async {
                EditorLaunchOutcome::SpawnFailed(
                    "exec failed Authorization: Bearer sk-live-secret-token-98765".to_string(),
                )
            },
        )
        .await
        .expect_err("spawn 失败必须返回结构化错误");
        assert_eq!(spawn_err.code, AppErrorCode::IoError);
        assert!(spawn_err.retryable);
        assert!(spawn_err.message.contains("无法启动系统外部编辑器"));
        assert!(!spawn_err.message.contains("sk-live-secret-token-98765"));
        let spawn_details_json = serde_json::to_string(&spawn_err.details).unwrap_or_default();
        assert!(!spawn_details_json.contains("sk-live-secret-token-98765"));

        // 4. 模拟 launcher 非零退出码 + URL 凭据脱敏
        let nonzero_err = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: snap.repo_id.clone(),
                path: "README.md".to_string(),
            },
            |_spec| async {
                EditorLaunchOutcome::NonZeroExit {
                    exit_code: Some(1),
                    stderr: "cannot open https://alice:super-secret-pass@example.com/repo.git"
                        .to_string(),
                }
            },
        )
        .await
        .expect_err("非零退出码必须返回结构化错误");
        assert_eq!(nonzero_err.code, AppErrorCode::IoError);
        assert!(nonzero_err.retryable);
        assert!(nonzero_err.message.contains("退出码 1"));
        assert!(!nonzero_err.message.contains("super-secret-pass"));
        let nonzero_details_json = serde_json::to_string(&nonzero_err.details).unwrap_or_default();
        assert!(!nonzero_details_json.contains("super-secret-pass"));

        // 5. 模拟 launcher 超时
        let timeout_err = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: snap.repo_id.clone(),
                path: "README.md".to_string(),
            },
            |_spec| async { EditorLaunchOutcome::TimedOut { timeout_ms: 5_000 } },
        )
        .await
        .expect_err("启动超时必须返回结构化错误");
        assert_eq!(timeout_err.code, AppErrorCode::IoError);
        assert!(timeout_err.retryable);
        assert!(timeout_err.message.contains("超时"));

        // 6. 关闭仓库后再次调用必须被拦截且绝不触发 launcher
        assert!(state
            .close_repo(&snap.repo_id)
            .await
            .expect("关闭隔离仓库失败"));
        let closed_calls = Arc::new(AtomicUsize::new(0));
        let closed_calls_ref = Arc::clone(&closed_calls);
        let closed_err = repo_open_in_editor_with_launcher(
            &state,
            OpenInEditorRequest {
                repo_id: snap.repo_id,
                path: "README.md".to_string(),
            },
            move |_spec| {
                closed_calls_ref.fetch_add(1, Ordering::SeqCst);
                async { EditorLaunchOutcome::Launched }
            },
        )
        .await
        .expect_err("已关闭仓库必须拒绝外部编辑器打开");
        assert_eq!(closed_err.code, AppErrorCode::InvalidInput);
        assert_eq!(closed_calls.load(Ordering::SeqCst), 0);
    });
}
