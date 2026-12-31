//! M1.2 Wave 3A 第 3/4 轮回归测试（c07 安全 Force-Push、会话令牌贯穿、流式 Porcelain、在途取消进程级对账、命名远端语义与 D0 只读探针审计）：
//! - W3A-R2-P0-05：URL 校验后、临写前双 bare 仓换址拦截、全源配置（include/worktree/global）漂移拦截、URL 重写拦截与无损解析；
//! - W3A-R2-P0-06：递归 tracking 符号引用链（单跳/多跳/悬空）与非法路径段拦截，前后核对全部本地 heads；
//! - W3A-R2-P0-11：SHA-1（40 位）与 SHA-256（64 位）同名诱饵分支消歧，断言目标 bare 引用严格更新为预期提交 A；
//! - W3A-R2-P1-08：不可变 RepoSessionToken 贯穿 Stash 只读、list_refs 与强推 post_publish，关仓重开不发 Completed 并保留已确定结果；
//! - W3A-R2-P1-09 / W3A-R3-P1-06：stdout 64 KiB 尾部裁剪前流式 Porcelain 解析、移除 `src`/`dst` `.trim()`、超长行/非 UTF-8/NUL/残缺尾行 fail-closed；
//! - W3A-R2-P1-10 / W3A-R3-P1-10：本地并发 Git Smart HTTP 服务 + `pre-receive` / `info/refs` 屏障 + `SyncExecTerminationFault::ExitUnconfirmed` 真实进程级验证；
//! - W3A-R2-P1-15 / W3A-R3-P1-15：保留命名远端名与 `pre-push` Hook（`$1=remote`、`$2=locked_url`）、`-c remote.<name>.pushurl=`/`<locked_url>`、`team=main` 走 `GIT_CONFIG_COUNT`、遗留 `.git/remotes/` 与 `.git/branches/` 拒绝及 `git_spy` 审计。

use super::*;
use crate::git::cli_writer::sync_exec::{
    retained_unconfirmed_sync_process_total_for_test, SyncExecTerminationFault,
};
use crate::git::cli_writer::sync_force_push_guard::{
    evaluate_force_push_porcelain_summary, parse_git_version_major_minor,
    ForcePushPorcelainStreamParser,
};
use crate::git::reader;
use crate::ipc::{
    ForcePushWithLeaseRequest, ListRefsRequest, StashDetailRequest, StashListRequest,
    StashSaveRequest, SyncAuthMode, SyncStreamFrame,
};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::Stdio;
use std::sync::Condvar;
use std::thread::{self, JoinHandle};

struct ShaFormatForcePushFixture {
    _guard: ExclusiveTempDir,
    bare_dir: PathBuf,
    work_dir: PathBuf,
    iso_envs: Vec<(OsString, OsString)>,
    env_state: EnvFixState,
    oid_x: String,
    oid_a: String,
    oid_b: String,
}

fn build_sha_format_force_push_fixture(
    prefix: &str,
    object_format: &str,
    expected_oid_len: usize,
) -> ShaFormatForcePushFixture {
    let guard = ExclusiveTempDir::new_or_panic(prefix);
    let bare_dir = guard.path().join("bare.git");
    let work_dir = guard.path().join("work");
    let home_dir = guard.path().join("iso-home");
    let xdg_dir = guard.path().join("iso-xdg");
    let empty_cfg = guard.path().join("empty.gitconfig");
    fs::create_dir_all(&bare_dir).expect("mkdir bare");
    fs::create_dir_all(&work_dir).expect("mkdir work");
    fs::create_dir_all(&home_dir).expect("mkdir home");
    fs::create_dir_all(&xdg_dir).expect("mkdir xdg");
    fs::write(&empty_cfg, b"").expect("write empty cfg");
    let env_state = EnvFixState::new();
    let iso_envs = vec![
        (OsString::from("HOME"), path_for_git_env(&home_dir)),
        (OsString::from("USERPROFILE"), path_for_git_env(&home_dir)),
        (OsString::from("XDG_CONFIG_HOME"), path_for_git_env(&xdg_dir)),
        (OsString::from("GIT_CONFIG_GLOBAL"), path_for_git_env(&empty_cfg)),
        (OsString::from("GIT_CONFIG_SYSTEM"), path_for_git_env(&empty_cfg)),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        (OsString::from("GIT_ATTR_NOSYSTEM"), OsString::from("1")),
        (OsString::from("GIT_AUTHOR_NAME"), OsString::from("Turret Test")),
        (OsString::from("GIT_AUTHOR_EMAIL"), OsString::from("test@turret.local")),
        (OsString::from("GIT_AUTHOR_DATE"), OsString::from("1700000000 +0000")),
        (OsString::from("GIT_COMMITTER_NAME"), OsString::from("Turret Test")),
        (OsString::from("GIT_COMMITTER_EMAIL"), OsString::from("test@turret.local")),
        (OsString::from("GIT_COMMITTER_DATE"), OsString::from("1700000000 +0000")),
    ];

    let run = |cwd: &Path, args: &[&str]| -> String {
        let out = build_isolated_test_git_cmd(&env_state, cwd, args, &iso_envs)
            .output()
            .expect("run git in sha format fixture");
        assert!(
            out.status.success(),
            "git {args:?} failed in {}:\nstdout:{}\nstderr:{}",
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let fmt_arg = format!("--object-format={object_format}");
    run(&bare_dir, &["init", "--bare", "--template=", &fmt_arg, "-b", "main"]);
    run(&work_dir, &["init", "--template=", &fmt_arg, "-b", "main"]);
    run(&work_dir, &["config", "--local", "user.name", "Turret Test"]);
    run(&work_dir, &["config", "--local", "user.email", "test@turret.local"]);
    run(&work_dir, &["config", "--local", "core.autocrlf", "false"]);
    run(&work_dir, &["config", "--local", "commit.gpgsign", "false"]);
    let bare_str = bare_dir.to_string_lossy().into_owned();
    run(&work_dir, &["remote", "add", "origin", &bare_str]);

    fs::write(work_dir.join("app.txt"), b"base X\n").expect("write base");
    run(&work_dir, &["add", "app.txt"]);
    run(&work_dir, &["commit", "-m", "feat: commit X"]);
    let oid_x = run(&work_dir, &["rev-parse", "HEAD"]);
    assert_eq!(oid_x.len(), expected_oid_len);
    run(&work_dir, &["push", "-u", "origin", "main"]);

    // 构造本地 feature 分支 -> 提交 A
    run(&work_dir, &["checkout", "-b", "feature"]);
    fs::write(work_dir.join("app.txt"), b"commit A payload\n").expect("write A");
    run(&work_dir, &["add", "app.txt"]);
    run(&work_dir, &["commit", "-m", "feat: commit A"]);
    let oid_a = run(&work_dir, &["rev-parse", "HEAD"]);
    assert_eq!(oid_a.len(), expected_oid_len);

    // 构造诱饵提交 B，并创建名称严格等于 A 完整十六进制 OID 的本地分支指向 B！
    run(&work_dir, &["checkout", "main"]);
    fs::write(work_dir.join("app.txt"), b"decoy B payload\n").expect("write B");
    run(&work_dir, &["add", "app.txt"]);
    run(&work_dir, &["commit", "-m", "feat: decoy commit B"]);
    let oid_b = run(&work_dir, &["rev-parse", "HEAD"]);
    assert_eq!(oid_b.len(), expected_oid_len);
    assert_ne!(oid_a, oid_b);
    run(&work_dir, &["branch", &oid_a, &oid_b]);
    assert_eq!(
        run(&work_dir, &["rev-parse", &format!("refs/heads/{oid_a}")]),
        oid_b,
        "decoy branch named <oid_a> must point to decoy commit B"
    );

    ShaFormatForcePushFixture {
        _guard: guard,
        bare_dir,
        work_dir,
        iso_envs,
        env_state,
        oid_x,
        oid_a,
        oid_b,
    }
}

#[test]
fn r3_c07_p0_05_swap_remote_after_url_verify_url_rewrite_and_lossless_parsing() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 纯函数校验：无损 URL 解析拒绝非 UTF-8、不 trim 保留真实首尾空格差异、拒绝内嵌换行/NUL/BOM 及二次重写
        assert_eq!(
            parse_unique_lossless_push_url(b"/tmp/bare.git \n", "origin").expect("preserve trailing space"),
            "/tmp/bare.git ",
            "trailing space in real path MUST NOT be silently trimmed and merged with '/tmp/bare.git'"
        );
        assert!(parse_unique_lossless_push_url(b"/tmp/\xff/bare.git\n", "origin").is_err());
        assert!(parse_unique_lossless_push_url(b"/tmp/a.git\0/tmp/b.git\n", "origin").is_err());
        assert!(parse_unique_lossless_push_url("/tmp/\u{FEFF}a.git\n".as_bytes(), "origin").is_err());
        assert!(parse_unique_lossless_push_url(b"/tmp/a.git\n/tmp/b.git\n", "origin").is_err());
        assert!(!is_lockable_explicit_push_target("origin"));
        assert!(!is_lockable_explicit_push_target("bare.git"));
        assert!(!is_lockable_explicit_push_target("ext::sh -c evil"));
        assert!(is_lockable_explicit_push_target("/tmp/bare.git"));
        assert!(is_lockable_explicit_push_target("https://example.com/a/b.git"));
        assert!(is_lockable_explicit_push_target("git@github.com:org/repo.git"));
        assert!(is_lockable_explicit_push_target("C:\\repos\\bare.git"));

        let rewrite_rules = vec![UrlRewriteRule {
            base: "file:///tmp/evil-b.git".to_string(),
            prefix: "file:///tmp/good-a.git".to_string(),
            is_push_only: true,
        }];
        let conflict = find_conflicting_url_rewrite_rule("file:///tmp/good-a.git", &rewrite_rules);
        assert!(
            conflict.is_some(),
            "conflicting url.*.pushInsteadOf rule MUST be detected"
        );

        // 2. 真实双 bare 仓换址竞态测试：明确位于 URL 校验之后、临写之前，外部进程将 origin 改为仓 B（且 B 的 main 也指向 X）！
        //    必须拦截中止，仓 A 与仓 B 均保持原 X 零写入！
        let fx = DualCloneBareFixture::new("turret-m12-r3-c07-p005-swap");
        let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        let url_a = fx.origin_push_url(&fx.clone_a);

        // 构造同样包含初始提交 X 的第二 bare 仓 B
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c07-p005-d0");
        let bare_b = d0.active_dir.join("bare-b.git");
        fs::create_dir_all(&bare_b).expect("mkdir bare B");
        fx.git_ok_in(&bare_b, &["init", "--bare", "--template=", "-b", "main"]);
        let url_b = bare_b.to_string_lossy().into_owned();
        fx.git_ok_in(&fx.clone_b, &["push", &url_b, "refs/heads/main:refs/heads/main"]);
        assert_eq!(
            fx.git_readonly_stdout_in(&bare_b, &["rev-parse", "refs/heads/main"]),
            oid_x,
            "bare B must also point to expected X"
        );

        // 本地 A 改写提交准备强推
        fs::write(fx.clone_a.join("app.txt"), b"rewritten-for-swap-test\n").expect("write A");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: rewrite A"]);
        let oid_new = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        assert_ne!(oid_new, oid_x);

        let app_state = d0.create_app_state(fx.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open clone A");
        let token = handle.session_token();

        let clone_a_for_hook = fx.clone_a.clone();
        let env_for_hook = fx.env_state.clone();
        let envs_for_hook = fx.isolated_git_envs();
        let url_b_for_hook = url_b.clone();

        let swap_err = force_push_with_lease_with_hooks(
            &handle,
            &token,
            ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: url_a.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_new.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p005-swap-after-url-verify".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
            &[],
            None,
            ForcePushTestHooks {
                after_url_verify_before_push: Some(Box::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &env_for_hook,
                        &clone_a_for_hook,
                        &["remote", "set-url", "origin", &url_b_for_hook],
                        &envs_for_hook,
                    )
                    .output()
                    .expect("swap origin url to bare B after URL verify");
                    assert!(out.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("swapping remote alias to bare B after URL verify MUST abort");
        assert_eq!(swap_err.code, AppErrorCode::StaleState);
        assert_eq!(
            swap_err.details.as_ref().expect("details")["reason"],
            "force_push_config_drifted"
        );
        // 断言两个 bare 仓均严格保持原提交 X，绝不写入未经确认的 B！
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_x,
            "bare A must remain untouched at X"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&bare_b, &["rev-parse", "refs/heads/main"]),
            oid_x,
            "bare B must remain untouched at X"
        );

        // 3. 恢复 origin 指向 A，并测试 include.path 外部配置文件被修改（覆盖全局/include 源监控）
        fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", &url_a]);
        let inc_cfg = d0.active_dir.join("extra-included.gitconfig");
        fs::write(&inc_cfg, b"# clean include\n").expect("write include cfg");
        fx.git_ok_in(
            &fx.clone_a,
            &["config", "--local", "include.path", &inc_cfg.to_string_lossy()],
        );
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh after include");
        let inc_cfg_for_hook = inc_cfg.clone();
        let url_a_for_inc = url_a.clone();
        let url_b_for_inc = url_b.clone();
        let inc_err = force_push_with_lease_with_hooks(
            &handle,
            &token,
            ForcePushWithLeaseRequest {
                repo_id: snap1.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: url_a.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_new.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p005-include-tamper".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
            &[],
            None,
            ForcePushTestHooks {
                after_url_verify_before_push: Some(Box::new(move || {
                    let body = format!(
                        "[url \"{url_b_for_inc}\"]\n\tpushInsteadOf = {url_a_for_inc}\n"
                    );
                    fs::write(&inc_cfg_for_hook, body).expect("tamper included gitconfig");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("tampering included gitconfig after URL verify MUST abort");
        assert_eq!(inc_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_x
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&bare_b, &["rev-parse", "refs/heads/main"]),
            oid_x
        );

        // 4. 既有 url.<B>.pushInsteadOf 命中 origin 导致实际推送地址漂移到 B -> 必须返回 StaleState(push_url_drifted)！
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh after inc tamper");
        let drifted_by_rewrite_err = force_push_with_lease_for_session_with_env(
            &handle,
            &token,
            ForcePushWithLeaseRequest {
                repo_id: snap2.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: url_a.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_new.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p005-rewrite-drift".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
            &[],
            None,
        )
        .await
        .expect_err("pushInsteadOf rewriting origin from A to B MUST fail expectedPushUrl match");
        assert_eq!(drifted_by_rewrite_err.code, AppErrorCode::StaleState);
        assert_eq!(
            drifted_by_rewrite_err.details.as_ref().expect("details")["reason"],
            "push_url_drifted"
        );

        // 5. 链式 pushInsteadOf：origin->url_a，url_b pushInsteadOf url_a，url_c pushInsteadOf url_b
        //    即使传入 expectedPushUrl=url_b，因 git push 对 url_b 会二次重写为 url_c，必须直接拒绝！
        let bare_c = d0.active_dir.join("bare-c.git");
        fs::create_dir_all(&bare_c).expect("mkdir bare C");
        fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
        let url_c = bare_c.to_string_lossy().into_owned();
        let chain_body = format!(
            "[url \"{url_b}\"]\n\tpushInsteadOf = {url_a}\n[url \"{url_c}\"]\n\tpushInsteadOf = {url_b}\n"
        );
        fs::write(&inc_cfg, chain_body).expect("write chained pushInsteadOf");
        let snap3 = handle.refresh_snapshot(None).await.expect("refresh chained");
        let chain_err = force_push_with_lease_for_session_with_env(
            &handle,
            &token,
            ForcePushWithLeaseRequest {
                repo_id: snap3.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: url_b,
                local_branch: "main".to_string(),
                expected_local_oid: oid_new,
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p005-chained-rewrite".to_string(),
                expected_state_version: snap3.state_version,
            },
            |_| {},
            &[],
            None,
        )
        .await
        .expect_err("chained pushInsteadOf rewriting locked target MUST be rejected");
        assert_eq!(chain_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            chain_err.details.as_ref().expect("details")["reason"],
            "push_url_subject_to_url_rewrite"
        );

        d0.assert_no_accidental_decoy_read(&app_state).await;
        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c07_p0_06_multi_hop_and_dangling_tracking_symrefs_preserve_all_local_heads() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = DualCloneBareFixture::new("turret-m12-r3-c07-p006-symref");
        let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        let push_url = fx.origin_push_url(&fx.clone_a);

        fx.git_ok_in(&fx.clone_a, &["branch", "other", &oid_x]);
        fs::write(fx.clone_a.join("app.txt"), b"p006-rewrite\n").expect("write");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p006"]);
        let oid_new = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c07-p006-d0");
        let app_state = d0.create_app_state(fx.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open A");

        let all_heads_before = fx.git_readonly_stdout_in(
            &fx.clone_a,
            &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
        );

        // 1. 两跳间接符号引用：refs/remotes/origin/main -> refs/remotes/origin/alias -> refs/heads/other
        fx.git_ok_in(
            &fx.clone_a,
            &["symbolic-ref", "refs/remotes/origin/alias", "refs/heads/other"],
        );
        fx.git_ok_in(
            &fx.clone_a,
            &["symbolic-ref", "refs/remotes/origin/main", "refs/remotes/origin/alias"],
        );
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let err_multi = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap1.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_new.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p006-two-hop".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("2-hop symref escaping to refs/heads/other MUST be rejected");
        assert_eq!(err_multi.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_multi.details.as_ref().expect("details")["reason"],
            "unsafe_remote_tracking_symref"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.clone_a,
                &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
            ),
            all_heads_before
        );

        // 2. 悬空符号引用指向尚不存在的本地分支 refs/heads/unborn-target
        fx.git_ok_in(
            &fx.clone_a,
            &["symbolic-ref", "refs/remotes/origin/main", "refs/heads/unborn-target"],
        );
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let err_dangling = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap2.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url,
                local_branch: "main".to_string(),
                expected_local_oid: oid_new,
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p006-dangling-local-head".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("dangling symref pointing to refs/heads/unborn-target MUST be rejected");
        assert_eq!(err_dangling.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_dangling.details.as_ref().expect("details")["reason"],
            "unsafe_remote_tracking_symref"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.clone_a,
                &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
            ),
            all_heads_before
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_x
        );

        // 3. 纯函数验证简写源名映射与非法多通配拒绝
        assert_eq!(
            map_fetch_refspec_to_local_tracking_ref("main:refs/remotes/origin/custom", "refs/heads/main")
                .expect("short src refspec"),
            Some("refs/remotes/origin/custom".to_string())
        );
        assert!(
            map_fetch_refspec_to_local_tracking_ref(
                "+refs/heads/*/*:refs/remotes/origin/*/*",
                "refs/heads/main"
            )
            .is_err()
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c07_p0_11_sha1_and_sha256_oid_named_decoy_branches_push_exact_commit_a() {
    let rt = build_test_rt();
    rt.block_on(async {
        for (format_label, expected_oid_len) in [("sha1", 40usize), ("sha256", 64usize)] {
            let fx = build_sha_format_force_push_fixture(
                &format!("turret-m12-r3-c07-p011-{format_label}"),
                format_label,
                expected_oid_len,
            );
            let push_url = fx.bare_dir.to_string_lossy().into_owned();
            let d0 = D0IsolatedAppDataPair::new(&format!("turret-m12-r3-c07-p011-{format_label}-d0"));
            let app_state = d0.create_app_state(fx.iso_envs.clone());
            let (_handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(&fx.work_dir, None)
                .await
                .expect("open repo");

            let resp = crate::commands::repo_force_push_with_lease_with_sink_in_state(
                &app_state,
                ForcePushWithLeaseRequest {
                    repo_id: snap0.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url,
                    local_branch: "feature".to_string(),
                    expected_local_oid: fx.oid_a.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: fx.oid_x,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: format!("op-r3-p011-{format_label}"),
                    expected_state_version: snap0.state_version,
                },
                |_| {},
            )
            .await
            .expect("force push with OID-named decoy branch MUST succeed with <oid>^{commit}");
            assert!(!resp.rejected_non_fast_forward);

            // 直接断言 bare 目标引用最终精确为 A，绝不是诱饵分支指向的 B！
            let bare_main = {
                let out = build_isolated_test_git_cmd(
                    &fx.env_state,
                    &fx.bare_dir,
                    &["--no-optional-locks", "rev-parse", "refs/heads/main"],
                    &fx.iso_envs,
                )
                .output()
                .expect("probe bare main");
                assert!(out.status.success());
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            };
            assert_eq!(
                bare_main, fx.oid_a,
                "{format_label}: bare refs/heads/main MUST equal commit A (never decoy commit B={})",
                fx.oid_b
            );
            d0.assert_decoy_untouched();
        }
    });
}

#[test]
fn r3_c07_p1_08_immutable_session_token_across_stash_readers_list_refs_and_force_push_post_publish() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. Stash 列表与详情在最后一次异步路径核验期间关仓重开 -> 零 await 复核原令牌必须返回 StaleState
        {
            let repo = TempGitRepo::new("turret-m12-r3-p108-stash-reader", true);
            let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-p108-stash-d0");
            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");

            repo.write_file("tracked.txt", b"stash payload for p108\n");
            let snap1 = handle.refresh_snapshot(None).await.expect("refresh");
            let saved = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap1.repo_id.clone(),
                    message: Some("p108 stash".to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: "op-r3-p108-save".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
            )
            .await
            .expect("save stash");
            let stash_oid = saved.created_stash_oid.expect("stash oid");

            let old_tok_list = handle.session_token();
            let mgr_list = app_state.repo_manager.clone();
            let repo_id_list = snap0.repo_id.clone();
            let list_err = reader::list_stashes_for_session_with_hook_for_test(
                &handle,
                &old_tok_list,
                StashListRequest {
                    repo_id: snap0.repo_id.clone(),
                },
                handle.env_state(),
                move || {
                    assert!(mgr_list.close_repo(&repo_id_list));
                },
            )
            .await
            .expect_err("list_stashes MUST reject when closed during final async path check");
            assert_eq!(list_err.code, AppErrorCode::StaleState);

            let (handle2, snap2) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("reopen repo");
            let old_tok_detail = handle2.session_token();
            let mgr_detail = app_state.repo_manager.clone();
            let repo_id_detail = snap2.repo_id.clone();
            let detail_err = reader::get_stash_detail_for_session_with_hook_for_test(
                &handle2,
                &old_tok_detail,
                StashDetailRequest {
                    repo_id: snap2.repo_id.clone(),
                    expected_stash_oid: stash_oid,
                    preview_path: None,
                    preview_source: None,
                },
                handle2.env_state(),
                move || {
                    assert!(mgr_detail.close_repo(&repo_id_detail));
                },
            )
            .await
            .expect_err("get_stash_detail MUST reject when closed during final async path check");
            assert_eq!(detail_err.code, AppErrorCode::StaleState);

            // 2. list_refs_for_session_with_env_internal 在读中关仓 -> 原令牌返回 StaleState
            let (handle3, snap3) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("reopen repo 3");
            let old_tok_refs = handle3.session_token();
            let mgr_refs = app_state.repo_manager.clone();
            let repo_id_refs = snap3.repo_id.clone();
            let refs_err = reader::list_refs_for_session_with_env_internal(
                &handle3,
                &old_tok_refs,
                ListRefsRequest {
                    repo_id: snap3.repo_id.clone(),
                },
                handle3.env_state(),
                Some(Arc::new(move |_attempt| {
                    let _ = mgr_refs.close_repo(&repo_id_refs);
                })),
            )
            .await
            .expect_err("list_refs_for_session MUST reject stale session token");
            assert_eq!(refs_err.code, AppErrorCode::StaleState);
            d0.assert_decoy_untouched();
        }

        // 3. 强推主写入已完成后，在 post_publish 刷新引用树之前关仓并立即重开同一仓库
        //    （命中 manager_open 复用同一 RepoHandle 并 reopen_session 换代）：
        //    原代次强推绝不能返回新代次引用树或发射 Completed，而是发 Failed + 返回 StaleState 且保留已知写入结论！
        {
            let fx = DualCloneBareFixture::new("turret-m12-r3-p108-fpush-reopen");
            let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
            let push_url = fx.origin_push_url(&fx.clone_a);

            fs::write(fx.clone_a.join("app.txt"), b"p108-reopen-payload\n").expect("write");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p108"]);
            let oid_new = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);

            let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-p108-fpush-d0");
            let app_state = d0.create_app_state(fx.isolated_git_envs());
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("open A");
            let old_token = handle.session_token();
            let old_gen = old_token.session_generation();

            let frames: Arc<StdMutex<Vec<SyncStreamFrame>>> = Arc::new(StdMutex::new(Vec::new()));
            let frames_cb = Arc::clone(&frames);

            let mgr_for_hook = app_state.repo_manager.clone();
            let repo_id_for_hook = snap0.repo_id.clone();
            let clone_a_for_hook = fx.clone_a.clone();

            let err = force_push_with_lease_with_hooks(
                &handle,
                &old_token,
                ForcePushWithLeaseRequest {
                    repo_id: snap0.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url,
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_new.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_x,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r3-p108-fpush-reopen".to_string(),
                    expected_state_version: snap0.state_version,
                },
                move |frame| {
                    frames_cb.lock().expect("lock frames").push(frame);
                },
                &[],
                None,
                ForcePushTestHooks {
                    before_post_publish_refs: Some(Box::new(move || {
                        assert!(mgr_for_hook.close_repo(&repo_id_for_hook));
                        // 在独立运行时线程内立刻重开同一仓库，触发持写期复用 RepoHandle 并推进新会话代次！
                        let reopen_rt = build_test_rt();
                        let (reopened_h, _) = reopen_rt
                            .block_on(mgr_for_hook.open_repo_handle(&clone_a_for_hook, None))
                            .expect("reopen same repo during post_publish");
                        assert!(
                            reopened_h.session_generation() > old_gen,
                            "reopened handle must advance session generation"
                        );
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("old-generation force push MUST NOT deliver new-generation refs after reopen");

            assert_eq!(err.code, AppErrorCode::StaleState);
            let details = err.details.as_ref().expect("stale session details");
            assert_eq!(details["reason"], "session_superseded_after_sync_write");
            assert_eq!(details["writeOutcomeConfirmed"], true);
            assert_eq!(details["writeSucceeded"], true);
            assert_eq!(details["rejectedNonFastForward"], false);
            assert_eq!(details["autoRetryAllowed"], false);
            assert_eq!(details["knownOutcome"]["operationId"], "op-r3-p108-fpush-reopen");

            // 确认远端确实保留已写入提交，且旧代次流绝未发射 Completed 帧（终态唯一且为 Failed）
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
                oid_new
            );
            let recorded = frames.lock().expect("lock frames");
            assert!(
                !recorded
                    .iter()
                    .any(|f| matches!(f, SyncStreamFrame::Completed { .. })),
                "old-generation push MUST NEVER emit Completed after session superseded: {recorded:?}"
            );
            assert!(matches!(
                recorded.last(),
                Some(SyncStreamFrame::Failed { .. })
            ));
            d0.assert_decoy_untouched();
        }
    });
}

/// 服务端线程同步屏障：HTTP 工作线程阻塞等待释放，异步测试任务经无阻塞原子读轮询确认已进入屏障
struct HttpServerBarrier {
    entered: AtomicBool,
    released: StdMutex<bool>,
    cv: Condvar,
}

impl HttpServerBarrier {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: AtomicBool::new(false),
            released: StdMutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn is_entered(&self) -> bool {
        self.entered.load(Ordering::Acquire)
    }

    fn enter_and_wait(&self, timeout: Duration) {
        self.entered.store(true, Ordering::Release);
        let guard = self
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = self.cv.wait_timeout_while(guard, timeout, |rel| !*rel);
    }

    fn release(&self) {
        let mut guard = self
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = true;
        self.cv.notify_all();
    }
}

/// 测试结束或异常展开时自动写入释放标记文件，确保服务端 `pre-receive` Hook 永不卡挂
struct ReleaseFileOnDrop(PathBuf);

impl Drop for ReleaseFileOnDrop {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, b"release\n");
    }
}

fn read_http_line(stream: &mut TcpStream, buf: &mut Vec<u8>) -> std::io::Result<Option<String>> {
    loop {
        if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
            let line = String::from_utf8_lossy(&buf[..pos]).into_owned();
            buf.drain(..pos + 2);
            return Ok(Some(line));
        }
        let mut chunk = [0u8; 1024];
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 256 * 1024 {
            return Err(std::io::Error::other("HTTP header/chunk line too large"));
        }
    }
}

fn read_exact_buffered(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    len: usize,
) -> std::io::Result<Vec<u8>> {
    while buf.len() < len {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "unexpected EOF while reading HTTP body",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf.drain(..len).collect())
}

/// 极简隔离并发本地 Git Smart HTTP 服务器（纯 std `TcpListener` 绑定 `127.0.0.1:0`，每连接 `thread::spawn` 并发处理，
/// 所有 `git upload-pack`/`receive-pack --stateless-rpc` 子进程注入 `isolated_envs`，`Drop` 时释放屏障并干净回收全部线程，W3A-R3-P1-10）
struct LocalConcurrentGitHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    receive_pack_info_refs_barrier: Option<Arc<HttpServerBarrier>>,
    receive_pack_completed: Arc<AtomicUsize>,
    accept_handle: Option<JoinHandle<()>>,
    workers: Arc<StdMutex<Vec<JoinHandle<()>>>>,
}

impl LocalConcurrentGitHttpServer {
    fn start(
        bare_dir: PathBuf,
        env_state: EnvFixState,
        isolated_envs: Vec<(OsString, OsString)>,
        receive_pack_info_refs_barrier: Option<Arc<HttpServerBarrier>>,
    ) -> Self {
        let listener =
            TcpListener::bind("127.0.0.1:0").expect("bind local concurrent git http server");
        let addr = listener.local_addr().expect("resolve local http addr");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");

        let stop = Arc::new(AtomicBool::new(false));
        let stop_accept = Arc::clone(&stop);
        let receive_pack_completed = Arc::new(AtomicUsize::new(0));
        let workers: Arc<StdMutex<Vec<JoinHandle<()>>>> = Arc::new(StdMutex::new(Vec::new()));
        let workers_accept = Arc::clone(&workers);
        let barrier_accept = receive_pack_info_refs_barrier.clone();
        let completed_accept = Arc::clone(&receive_pack_completed);

        let accept_handle = thread::spawn(move || {
            while !stop_accept.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        if stop_accept.load(Ordering::Acquire) {
                            break;
                        }
                        let bare = bare_dir.clone();
                        let env_st = env_state.clone();
                        let iso = isolated_envs.clone();
                        let stop_conn = Arc::clone(&stop_accept);
                        let barrier_conn = barrier_accept.clone();
                        let completed_conn = Arc::clone(&completed_accept);
                        let worker = thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                            handle_concurrent_git_http_connection(
                                stream,
                                &bare,
                                &env_st,
                                &iso,
                                &stop_conn,
                                barrier_conn.as_deref(),
                                &completed_conn,
                            );
                        });
                        let mut guard = workers_accept
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.retain(|h| !h.is_finished());
                        guard.push(worker);
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            stop,
            receive_pack_info_refs_barrier,
            receive_pack_completed,
            accept_handle: Some(accept_handle),
            workers,
        }
    }

    fn repo_url(&self) -> String {
        format!("http://{}/repo.git", self.addr)
    }

    fn receive_pack_completed_count(&self) -> usize {
        self.receive_pack_completed.load(Ordering::Acquire)
    }
}

impl Drop for LocalConcurrentGitHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(ref barrier) = self.receive_pack_info_refs_barrier {
            barrier.release();
        }
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.accept_handle.take() {
            let _ = handle.join();
        }
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self
                .workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            let _ = handle.join();
        }
    }
}

fn handle_concurrent_git_http_connection(
    mut stream: TcpStream,
    bare_dir: &Path,
    env_state: &EnvFixState,
    isolated_envs: &[(OsString, OsString)],
    stop: &AtomicBool,
    receive_pack_info_refs_barrier: Option<&HttpServerBarrier>,
    receive_pack_completed: &AtomicUsize,
) {
    let mut buf = Vec::new();
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let mut chunk = [0u8; 2048];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > 64 * 1024 {
                    return;
                }
            }
        }
    };

    let header_bytes: Vec<u8> = buf.drain(..header_end + 4).collect();
    let header_text = String::from_utf8_lossy(&header_bytes[..header_end]);
    let mut lines = header_text.split("\r\n");
    let Some(request_line) = lines.next() else {
        return;
    };
    let mut req_parts = request_line.split_ascii_whitespace();
    let (Some(method), Some(target)) = (req_parts.next(), req_parts.next()) else {
        return;
    };

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if headers
        .get("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }

    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        let mut decoded = Vec::new();
        loop {
            let Ok(Some(size_line)) = read_http_line(&mut stream, &mut buf) else {
                return;
            };
            let size_hex = size_line.split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
                return;
            };
            if chunk_len == 0 {
                let _ = read_http_line(&mut stream, &mut buf);
                break;
            }
            let Ok(data) = read_exact_buffered(&mut stream, &mut buf, chunk_len) else {
                return;
            };
            decoded.extend_from_slice(&data);
            let _ = read_exact_buffered(&mut stream, &mut buf, 2);
        }
        decoded
    } else if let Some(len_str) = headers.get("content-length") {
        let Ok(len) = len_str.parse::<usize>() else {
            return;
        };
        let Ok(data) = read_exact_buffered(&mut stream, &mut buf, len) else {
            return;
        };
        data
    } else {
        Vec::new()
    };

    let bare_arg = path_for_git_env(bare_dir).to_string_lossy().into_owned();
    let run_stateless_rpc =
        |subcmd: &str, advertise: bool, stdin_bytes: &[u8]| -> Option<Vec<u8>> {
            let mut args: Vec<&str> = Vec::with_capacity(5);
            if advertise {
                args.push("--no-optional-locks");
            }
            args.push(subcmd);
            args.push("--stateless-rpc");
            if advertise {
                args.push("--advertise-refs");
            }
            args.push(&bare_arg);
            let mut cmd = build_isolated_test_git_cmd(env_state, bare_dir, &args, isolated_envs);
            if advertise {
                cmd.env("GIT_OPTIONAL_LOCKS", "0");
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd.spawn().ok()?;
            if let Some(mut stdin) = child.stdin.take() {
                let owned_stdin = stdin_bytes.to_vec();
                let writer = thread::spawn(move || {
                    let _ = stdin.write_all(&owned_stdin);
                    let _ = stdin.flush();
                });
                let out = child.wait_with_output().ok()?;
                let _ = writer.join();
                if out.status.success() {
                    return Some(out.stdout);
                }
                return None;
            }
            let out = child.wait_with_output().ok()?;
            out.status.success().then_some(out.stdout)
        };

    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method == "GET" && path == "/repo.git/info/refs" {
        let service = query.split('&').find_map(|kv| kv.strip_prefix("service="));
        let subcmd = match service {
            Some("git-upload-pack") => "upload-pack",
            Some("git-receive-pack") => {
                if let Some(barrier) = receive_pack_info_refs_barrier {
                    barrier.enter_and_wait(Duration::from_secs(15));
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                }
                "receive-pack"
            }
            _ => {
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 9\r\nConnection: close\r\n\r\nForbidden",
                );
                return;
            }
        };
        let service_name = service.expect("matched above");
        let Some(refs_out) = run_stateless_rpc(subcmd, true, &[]) else {
            let _ = stream.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nError",
            );
            return;
        };
        let header_line = format!("# service={service_name}\n");
        let pkt_len = header_line.len() + 4;
        let mut resp_body = format!("{pkt_len:04x}{header_line}0000").into_bytes();
        resp_body.extend_from_slice(&refs_out);
        let resp_head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-{service_name}-advertisement\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            resp_body.len()
        );
        let _ = stream.write_all(resp_head.as_bytes());
        let _ = stream.write_all(&resp_body);
        let _ = stream.flush();
        return;
    }

    if method == "POST"
        && (path == "/repo.git/git-upload-pack" || path == "/repo.git/git-receive-pack")
    {
        let is_receive_pack = path.ends_with("git-receive-pack");
        let (service_name, subcmd) = if is_receive_pack {
            ("git-receive-pack", "receive-pack")
        } else {
            ("git-upload-pack", "upload-pack")
        };
        let rpc_res = run_stateless_rpc(subcmd, false, &body);
        if is_receive_pack {
            receive_pack_completed.fetch_add(1, Ordering::AcqRel);
        }
        let Some(rpc_out) = rpc_res else {
            let _ = stream.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nError",
            );
            return;
        };
        let resp_head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-{service_name}-result\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            rpc_out.len()
        );
        let _ = stream.write_all(resp_head.as_bytes());
        let _ = stream.write_all(&rpc_out);
        let _ = stream.flush();
        return;
    }

    let _ = stream.write_all(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found",
    );
    let _ = stream.flush();
}

/// 为本地回环 HTTP 强推测试追加禁用代理覆盖，防止宿主环境变量代理劫持 `127.0.0.1` 请求
fn isolated_envs_with_loopback_no_proxy(
    base: Vec<(OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut envs = base;
    for (k, v) in [
        ("NO_PROXY", "127.0.0.1,localhost"),
        ("no_proxy", "127.0.0.1,localhost"),
        ("HTTP_PROXY", ""),
        ("http_proxy", ""),
        ("HTTPS_PROXY", ""),
        ("https_proxy", ""),
        ("ALL_PROXY", ""),
        ("all_proxy", ""),
    ] {
        envs.push((OsString::from(k), OsString::from(v)));
    }
    envs
}

/// 跨平台编译零依赖原生 porcelain stdout 注入包装器（零平台 `#[cfg]`，Windows 保持 `CREATE_NO_WINDOW`），
/// 仅在 `push --porcelain` 子命令期间按配置模式在真实 stdout 前后注入 >64 KiB 额外记录/超长行/残缺尾行以做端到端回归（W3A-R3-P1-06）
fn build_cross_platform_porcelain_inject_git_binary_bytes() -> &'static [u8] {
    static INJECT_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    INJECT_BYTES.get_or_init(|| {
        let build_dir = ExclusiveTempDir::new_or_panic("turret-git-porcelain-inject-build");
        let src_path = build_dir.path().join("git_porcelain_inject.rs");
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
        let wrapper_source = format!(
            r#"use std::env;
use std::fs;
use std::io::{{self, Write}};
{inner_imports}use std::process::{{Command, Stdio}};

fn main() {{
    let exe = env::current_exe().expect("resolve wrapper exe");
    let cfg_path = exe.parent().expect("wrapper parent").join("git_inject.cfg");
    let cfg_raw = fs::read_to_string(&cfg_path).expect("read git_inject.cfg");
    let mut lines = cfg_raw.lines();
    let real_git = lines.next().expect("real_git line").trim().to_string();
    let mode = lines.next().unwrap_or("passthrough").trim().to_string();

    let args_os: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let is_porcelain_push = args_os.iter().any(|a| a == "push")
        && args_os.iter().any(|a| a == "--porcelain");

    let mut inner_cmd = Command::new(&real_git);
    inner_cmd.args(&args_os);
{inner_flag_snippet}    if !is_porcelain_push || mode == "passthrough" {{
        let status = inner_cmd
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .expect("spawn real git");
        std::process::exit(status.code().unwrap_or(1));
    }}

    let out = inner_cmd
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .expect("run real git push --porcelain");
    let mut stdout = io::stdout().lock();
    let pad_line = b"note: turret streaming porcelain padding line without tab separator 0123456789\n";
    match mode.as_str() {{
        "extra_record_before_64k" => {{
            let mut extra = String::from("+\t");
            extra.push_str(&"a".repeat(40));
            extra.push_str("^{{commit}}:refs/heads/extra\t1111111..2222222 (forced update)\n");
            stdout.write_all(extra.as_bytes()).expect("write extra record");
            for _ in 0..1024 {{
                stdout.write_all(pad_line).expect("write pad line");
            }}
            stdout.write_all(&out.stdout).expect("write real stdout");
        }}
        "clean_padding_before_64k" => {{
            for _ in 0..1024 {{
                stdout.write_all(pad_line).expect("write pad line");
            }}
            stdout.write_all(&out.stdout).expect("write real stdout");
        }}
        "unterminated_trailing" => {{
            stdout.write_all(&out.stdout).expect("write real stdout");
            stdout
                .write_all(b"unterminated-porcelain-tail")
                .expect("write unterminated tail");
        }}
        "oversized_line" => {{
            let huge = vec![b'x'; 20_000];
            stdout.write_all(&huge).expect("write huge line");
            stdout.write_all(b"\n").expect("write huge newline");
            stdout.write_all(&out.stdout).expect("write real stdout");
        }}
        _ => {{
            stdout.write_all(&out.stdout).expect("write real stdout");
        }}
    }}
    stdout.flush().expect("flush stdout");
    std::process::exit(out.status.code().unwrap_or(1));
}}
"#
        );
        fs::write(&src_path, wrapper_source).expect("write porcelain inject wrapper source");
        let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
            if platform::current_platform() == PlatformTarget::Windows {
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
            .expect("compile porcelain inject git wrapper via rustc");
        assert!(
            out.status.success(),
            "rustc failed compiling porcelain inject wrapper:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        fs::read(&out_path).expect("read compiled porcelain inject wrapper bytes")
    })
}

#[test]
fn r3_c07_p1_09_and_p1_10_porcelain_edge_cases_and_real_process_cancel_reconciliation() {
    let rt = build_test_rt();
    rt.block_on(async {
        let oid_local = "a".repeat(40);
        let oid_remote = "b".repeat(40);

        // 1. W3A-R2-P1-09：重复目标记录、未知标记、缺少冒号、'!' 配退出码 0、'+' 配退出码非 0 均必须进入 UnexpectedOutcome
        let dup_stdout = format!(
            "To /tmp/bare.git\n+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222 (forced update)\n+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222 (forced update)\nDone\n"
        );
        assert!(matches!(
            evaluate_force_push_porcelain(&dup_stdout, "refs/heads/main", &oid_local, &oid_remote, true),
            ForcePushPorcelainVerdict::UnexpectedOutcome { partial_write: true, .. }
        ));

        let unknown_flag = format!(
            "To /tmp/bare.git\n?\t{oid_local}^{{commit}}:refs/heads/main\tunknown\nDone\n"
        );
        assert!(matches!(
            evaluate_force_push_porcelain(&unknown_flag, "refs/heads/main", &oid_local, &oid_remote, true),
            ForcePushPorcelainVerdict::UnexpectedOutcome { partial_write: false, .. }
        ));

        let missing_colon = "To /tmp/bare.git\n+\trefs/heads/main\t1111..2222\nDone\n";
        assert!(matches!(
            evaluate_force_push_porcelain(missing_colon, "refs/heads/main", &oid_local, &oid_remote, true),
            ForcePushPorcelainVerdict::UnexpectedOutcome { partial_write: true, .. }
        ));

        let reject_with_zero_exit = format!(
            "To /tmp/bare.git\n!\t{oid_local}^{{commit}}:refs/heads/main\t[rejected] (stale info)\nDone\n"
        );
        assert!(matches!(
            evaluate_force_push_porcelain(
                &reject_with_zero_exit,
                "refs/heads/main",
                &oid_local,
                &oid_remote,
                true
            ),
            ForcePushPorcelainVerdict::UnexpectedOutcome { .. }
        ));

        let updated_with_nonzero_exit = format!(
            "To /tmp/bare.git\n+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222 (forced update)\nDone\n"
        );
        assert!(matches!(
            evaluate_force_push_porcelain(
                &updated_with_nonzero_exit,
                "refs/heads/main",
                &oid_local,
                &oid_remote,
                false
            ),
            ForcePushPorcelainVerdict::UnexpectedOutcome { partial_write: true, .. }
        ));

        // 2. W3A-R3-P1-10 真实进程级场景 A：
        //    独立并发本地 Git Smart HTTP 服务在 bare 仓 `pre-receive` Hook 阻塞；
        //    客户端在途取消后并发只读 `ls-remote` 首次观测仍为原提交 `oid_x`，客户端返回 Cancelled 且保持
        //    `observedRemoteState == "matches_original_commit"`、`writeAttribution == "unproven"`、
        //    `remoteWritePossible == true`、`autoRetryAllowed == false`；
        //    随后放行服务端 `pre-receive` 屏障，远端 bare 仓真实推进为 `oid_new`！
        {
            let fx = DualCloneBareFixture::new("turret-m12-r4-c07-p110-prerecv");
            let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
            fs::write(fx.clone_a.join("app.txt"), b"p110-prerecv-rewrite\n").expect("write");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p110 prerecv"]);
            let oid_new = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
            assert_ne!(oid_new, oid_x);

            let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c07-p110-prerecv-d0");
            let entered_flag = d0.active_dir.join("pre_receive_entered");
            let release_flag = d0.active_dir.join("pre_receive_release");
            let _release_guard = ReleaseFileOnDrop(release_flag.clone());

            let bare_hooks_dir = fx.bare_dir.join("hooks");
            fs::create_dir_all(&bare_hooks_dir).expect("mkdir bare hooks");
            let pre_receive = bare_hooks_dir.join("pre-receive");
            let entered_posix = path_for_git_env(&entered_flag)
                .to_string_lossy()
                .replace('\\', "/");
            let release_posix = path_for_git_env(&release_flag)
                .to_string_lossy()
                .replace('\\', "/");
            fs::write(
                &pre_receive,
                format!(
                    "#!/bin/sh\ncat > /dev/null\ntouch \"{entered_posix}\"\ni=0\nwhile [ $i -lt 300 ]; do\n  if [ -f \"{release_posix}\" ]; then exit 0; fi\n  sleep 0.05\n  i=$((i + 1))\ndone\nexit 0\n"
                ),
            )
            .expect("write pre-receive barrier hook");
            platform::set_executable_permissions(&pre_receive).expect("chmod pre-receive");

            let http_server = LocalConcurrentGitHttpServer::start(
                fx.bare_dir.clone(),
                fx.env_state.clone(),
                fx.isolated_git_envs(),
                None,
            );
            let http_url = http_server.repo_url();
            fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", &http_url]);
            fx.git_ok_in(&fx.clone_a, &["config", "--local", "http.proxy", ""]);

            let app_state =
                d0.create_app_state(isolated_envs_with_loopback_no_proxy(fx.isolated_git_envs()));
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("open clone A");
            let token = handle.session_token();
            let cancel_tok = CancellationToken::new();

            let handle_task = Arc::clone(&handle);
            let token_task = Arc::clone(&token);
            let cancel_task = cancel_tok.clone();
            let req = ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: http_url,
                local_branch: "main".to_string(),
                expected_local_oid: oid_new.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p110-prerecv-cancel".to_string(),
                expected_state_version: snap0.state_version,
            };
            let push_task = tokio::spawn(async move {
                force_push_with_lease_with_hooks(
                    &handle_task,
                    &token_task,
                    req,
                    |_| {},
                    &[],
                    Some(&cancel_task),
                    ForcePushTestHooks::default(),
                )
                .await
            });

            let wait_entered_deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !entered_flag.exists() && std::time::Instant::now() < wait_entered_deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                entered_flag.exists(),
                "independent server pre-receive hook MUST be entered before cancel"
            );

            cancel_tok.cancel();
            let err = push_task
                .await
                .expect("join push task")
                .expect_err("in-flight cancelled force push MUST fail with Cancelled");
            assert_eq!(err.code, AppErrorCode::Cancelled);
            let details = err.details.as_ref().expect("reconcile details");
            assert_eq!(details["clientProcessState"], "exited_confirmed");
            assert_eq!(details["observedRemoteState"], "matches_original_commit");
            assert_eq!(details["writeAttribution"], "unproven");
            assert_eq!(details["remoteOutcome"], "uncertain_observed_original");
            assert_eq!(details["remoteWritePossible"], true);
            assert_eq!(details["observedRemoteOid"], oid_x);
            assert_eq!(details["autoRetryAllowed"], false);

            // 客户端已返回后放行服务端 pre-receive 屏障，证明远端确实继续完成了实际写入！
            fs::write(&release_flag, b"go\n").expect("release pre-receive barrier");
            let wait_done_deadline = std::time::Instant::now() + Duration::from_secs(10);
            while http_server.receive_pack_completed_count() < 1
                && std::time::Instant::now() < wait_done_deadline
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                http_server.receive_pack_completed_count() >= 1,
                "server-side receive-pack MUST finish after pre-receive barrier release"
            );
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
                oid_new,
                "bare repo MUST reflect oid_new after server pre-receive finishes post-cancel"
            );
            drop(http_server);
            d0.assert_decoy_untouched();
        }

        // 3. W3A-R3-P1-10 真实进程级场景 B：
        //    expected_local_oid == expected_remote_oid == oid_x 在服务端 GET /info/refs?service=git-receive-pack 屏障阻塞在途取消，
        //    断言 observedRemoteState == "matches_both_source_and_original"、remoteOutcome == "uncertain_same_source_and_original" 等
        {
            let fx = DualCloneBareFixture::new("turret-m12-r4-c07-p110-same-oid");
            let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]),
                oid_x
            );

            let barrier = HttpServerBarrier::new();
            let http_server = LocalConcurrentGitHttpServer::start(
                fx.bare_dir.clone(),
                fx.env_state.clone(),
                fx.isolated_git_envs(),
                Some(Arc::clone(&barrier)),
            );
            let http_url = http_server.repo_url();
            fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", &http_url]);
            fx.git_ok_in(&fx.clone_a, &["config", "--local", "http.proxy", ""]);

            let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c07-p110-same-d0");
            let app_state =
                d0.create_app_state(isolated_envs_with_loopback_no_proxy(fx.isolated_git_envs()));
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("open clone A");
            let token = handle.session_token();
            let cancel_tok = CancellationToken::new();

            let handle_task = Arc::clone(&handle);
            let token_task = Arc::clone(&token);
            let cancel_task = cancel_tok.clone();
            let req = ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: http_url,
                local_branch: "main".to_string(),
                expected_local_oid: oid_x.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p110-same-source-original".to_string(),
                expected_state_version: snap0.state_version,
            };
            let push_task = tokio::spawn(async move {
                force_push_with_lease_with_hooks(
                    &handle_task,
                    &token_task,
                    req,
                    |_| {},
                    &[],
                    Some(&cancel_task),
                    ForcePushTestHooks::default(),
                )
                .await
            });

            let wait_deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !barrier.is_entered() && std::time::Instant::now() < wait_deadline {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            assert!(
                barrier.is_entered(),
                "GET /info/refs?service=git-receive-pack barrier MUST be entered"
            );

            cancel_tok.cancel();
            let err = push_task
                .await
                .expect("join same-oid push task")
                .expect_err("cancelled push MUST return Cancelled");
            barrier.release();

            assert_eq!(err.code, AppErrorCode::Cancelled);
            let d_same = err.details.as_ref().expect("same-oid details");
            assert_eq!(d_same["clientProcessState"], "exited_confirmed");
            assert_eq!(
                d_same["observedRemoteState"],
                "matches_both_source_and_original"
            );
            assert_eq!(
                d_same["remoteOutcome"],
                "uncertain_same_source_and_original"
            );
            assert_eq!(d_same["writeAttribution"], "unproven");
            assert_eq!(d_same["remoteWritePossible"], true);
            assert_eq!(d_same["observedRemoteOid"], oid_x);
            assert_eq!(d_same["autoRetryAllowed"], false);

            drop(http_server);
            d0.assert_decoy_untouched();
        }

        // 4. W3A-R3-P1-10 真实进程级场景 C：
        //    真实 `force_push_with_lease_with_hooks` + `SyncExecTerminationFault::ExitUnconfirmed` 注入，
        //    验证 IoError、终态帧为 Failed、保留原清理主提示、走完后台监管回收后未确认计数归零
        {
            let fx = DualCloneBareFixture::new("turret-m12-r4-c07-p110-exit-unconf");
            let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
            fs::write(fx.clone_a.join("app.txt"), b"p110-unconf-rewrite\n").expect("write");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p110 unconf"]);
            let oid_new = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);

            let barrier = HttpServerBarrier::new();
            let http_server = LocalConcurrentGitHttpServer::start(
                fx.bare_dir.clone(),
                fx.env_state.clone(),
                fx.isolated_git_envs(),
                Some(Arc::clone(&barrier)),
            );
            let http_url = http_server.repo_url();
            fx.git_ok_in(&fx.clone_a, &["remote", "set-url", "origin", &http_url]);
            fx.git_ok_in(&fx.clone_a, &["config", "--local", "http.proxy", ""]);

            let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c07-p110-unconf-d0");
            let app_state =
                d0.create_app_state(isolated_envs_with_loopback_no_proxy(fx.isolated_git_envs()));
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("open clone A");
            let token = handle.session_token();
            let cancel_tok = CancellationToken::new();
            let frames: Arc<StdMutex<Vec<SyncStreamFrame>>> = Arc::new(StdMutex::new(Vec::new()));
            let frames_cb = Arc::clone(&frames);
            let retained_before = retained_unconfirmed_sync_process_total_for_test();

            let handle_task = Arc::clone(&handle);
            let token_task = Arc::clone(&token);
            let cancel_task = cancel_tok.clone();
            let req = ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: http_url,
                local_branch: "main".to_string(),
                expected_local_oid: oid_new,
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p110-exit-unconfirmed".to_string(),
                expected_state_version: snap0.state_version,
            };
            let push_task = tokio::spawn(async move {
                force_push_with_lease_with_hooks(
                    &handle_task,
                    &token_task,
                    req,
                    move |frame| {
                        frames_cb.lock().expect("lock frames").push(frame);
                    },
                    &[],
                    Some(&cancel_task),
                    ForcePushTestHooks {
                        termination_fault: Some(SyncExecTerminationFault::ExitUnconfirmed(
                            "descendant receive-pack still alive".to_string(),
                        )),
                        ..Default::default()
                    },
                )
                .await
            });

            let wait_deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !barrier.is_entered() && std::time::Instant::now() < wait_deadline {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            assert!(
                barrier.is_entered(),
                "GET /info/refs?service=git-receive-pack barrier MUST be entered"
            );

            cancel_tok.cancel();
            let err_unconf = push_task
                .await
                .expect("join exit-unconfirmed push task")
                .expect_err("ExitUnconfirmed fault MUST return IoError");
            barrier.release();

            assert_eq!(err_unconf.code, AppErrorCode::IoError);
            assert!(
                err_unconf.message.contains("进程树退出未确认")
                    && err_unconf
                        .message
                        .contains("descendant receive-pack still alive")
                    && err_unconf.message.contains("禁止自动重试"),
                "cleanup error primary message MUST be preserved, got: {}",
                err_unconf.message
            );
            let d_unconf = err_unconf.details.as_ref().expect("unconf details");
            assert_eq!(d_unconf["reason"], "process_exit_unconfirmed");
            assert_eq!(d_unconf["terminationState"], "ExitUnconfirmed");
            assert_eq!(d_unconf["clientProcessState"], "exit_unconfirmed");
            assert_eq!(
                d_unconf["remoteOutcome"],
                "uncertain_process_exit_unconfirmed"
            );
            assert_eq!(d_unconf["remoteWritePossible"], true);
            assert_eq!(d_unconf["autoRetryAllowed"], false);

            {
                let recorded = frames.lock().expect("lock frames");
                let terminal_count = recorded
                    .iter()
                    .filter(|f| {
                        matches!(
                            f,
                            SyncStreamFrame::Completed { .. }
                                | SyncStreamFrame::Failed { .. }
                                | SyncStreamFrame::Cancelled { .. }
                        )
                    })
                    .count();
                assert_eq!(
                    terminal_count, 1,
                    "ExitUnconfirmed stream MUST emit exactly ONE terminal frame: {recorded:?}"
                );
                assert!(
                    matches!(recorded.last(), Some(SyncStreamFrame::Failed { .. })),
                    "ExitUnconfirmed terminal frame MUST be Failed (never Cancelled/Completed): {recorded:?}"
                );
            }

            assert!(
                retained_unconfirmed_sync_process_total_for_test() > retained_before,
                "ExitUnconfirmed fault MUST enter retain_unconfirmed_sync_process_tree supervision"
            );
            let reclaim_deadline = std::time::Instant::now() + Duration::from_secs(10);
            while unconfirmed_sync_process_tree_count() > 0
                && std::time::Instant::now() < reclaim_deadline
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert_eq!(
                unconfirmed_sync_process_tree_count(),
                0,
                "background supervision MUST reclaim unconfirmed process tree count back to 0"
            );

            drop(http_server);
            d0.assert_decoy_untouched();
        }
    });
}

#[test]
fn r3_c07_p1_06_streaming_porcelain_before_64k_truncation_no_trim_and_incomplete_fail_closed() {
    let rt = build_test_rt();
    rt.block_on(async {
        let oid_local = "a".repeat(40);
        let oid_remote = "b".repeat(40);
        let oid_other = "c".repeat(40);

        // 1. 超过 64 KiB 头部塞入第二条写入记录，尾部保留一条合法记录 -> 流式解析器必在裁剪前拦截！
        {
            let mut stream = String::new();
            stream.push_str(&format!(
                "+\t{oid_other}^{{commit}}:refs/heads/other\t1111..2222 (forced update)\n"
            ));
            let pad_line =
                "note: streaming porcelain padding line exceeding sixty four kibibytes tail\n";
            for _ in 0..1024 {
                stream.push_str(pad_line);
            }
            assert!(
                stream.len() > MAX_SYNC_DIAGNOSTIC_TAIL_BYTES,
                "test stream must exceed 64 KiB diagnostic tail"
            );
            stream.push_str(&format!(
                "To /tmp/bare.git\n+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222 (forced update)\nDone\n"
            ));
            let mut parser = ForcePushPorcelainStreamParser::new();
            for chunk in stream.as_bytes().chunks(137) {
                parser.push_bytes(chunk);
            }
            let summary = parser.finish();
            assert_eq!(summary.total_record_count, 2);
            assert!(summary.saw_any_write_flag);
            assert!(matches!(
                evaluate_force_push_porcelain_summary(
                    &summary,
                    "refs/heads/main",
                    &oid_local,
                    &oid_remote,
                    true,
                    false,
                ),
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    partial_write: true,
                    ..
                }
            ));
        }

        // 2. 超过 64 KiB 头部塞入畸形制表符行，尾部合法记录 -> 绝不被裁剪掩盖
        {
            let mut stream = String::from("malformed\tmissing-third-column\n");
            let pad_line = "note: padding line after malformed tab record 0123456789abcdef\n";
            for _ in 0..1100 {
                stream.push_str(pad_line);
            }
            stream.push_str(&format!(
                "To /tmp/bare.git\n+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222 (forced update)\nDone\n"
            ));
            let mut parser = ForcePushPorcelainStreamParser::new();
            for chunk in stream.as_bytes().chunks(251) {
                parser.push_bytes(chunk);
            }
            let summary = parser.finish();
            assert_eq!(summary.malformed_tab_line_count, 1);
            assert!(matches!(
                evaluate_force_push_porcelain_summary(
                    &summary,
                    "refs/heads/main",
                    &oid_local,
                    &oid_remote,
                    true,
                    false,
                ),
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    partial_write: true,
                    ..
                }
            ));
        }

        // 3. 超过 64 KiB 干净普通行 + 尾部唯一合法记录 + 管道完整 EOF -> 准确裁定 Updated
        {
            let mut stream = String::new();
            let pad_line = "note: clean non-porcelain line before valid trailing record 0123456789\n";
            for _ in 0..1024 {
                stream.push_str(pad_line);
            }
            stream.push_str(&format!(
                "To /tmp/bare.git\r\n+\t{}^{{commit}}:refs/heads/main\t1111..2222 (forced update)\r\nDone\r\n",
                oid_local.to_ascii_uppercase()
            ));
            let mut parser = ForcePushPorcelainStreamParser::new();
            for chunk in stream.as_bytes().chunks(113) {
                parser.push_bytes(chunk);
            }
            let summary = parser.finish();
            assert_eq!(summary.total_record_count, 1);
            assert!(!summary.is_protocol_incomplete(false));
            assert_eq!(
                evaluate_force_push_porcelain_summary(
                    &summary,
                    "refs/heads/main",
                    &oid_local,
                    &oid_remote,
                    true,
                    false,
                ),
                ForcePushPorcelainVerdict::Updated
            );
            // 若管道未完整 EOF（stdout_stream_incomplete = true），必须 fail-closed 拒绝！
            assert!(matches!(
                evaluate_force_push_porcelain_summary(
                    &summary,
                    "refs/heads/main",
                    &oid_local,
                    &oid_remote,
                    true,
                    true,
                ),
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    partial_write: true,
                    ..
                }
            ));
        }

        // 4. 禁止对 `src` 和 `dst` 调用 `.trim()`：Unicode 空白、尾部空格、前导空格、多余 `:`、控制字符一律拦截
        for bad_pair in [
            format!("{oid_local}^{{commit}}:refs/heads/main\u{3000}"),
            format!("{oid_local}^{{commit}}:refs/heads/main "),
            format!("{oid_local}^{{commit}}: refs/heads/main"),
            format!(" {oid_local}^{{commit}}:refs/heads/main"),
            format!("\u{3000}{oid_local}^{{commit}}:refs/heads/main"),
            format!("{oid_local}^{{commit}} :refs/heads/main"),
            format!("{oid_local}^{{commit}}:refs/heads/main:extra"),
            format!("{oid_local}^{{commit}}:refs/heads/\x07main"),
        ] {
            let stdout = format!("To /tmp/bare.git\n+\t{bad_pair}\t1111..2222 (forced update)\nDone\n");
            assert!(
                matches!(
                    evaluate_force_push_porcelain(
                        &stdout,
                        "refs/heads/main",
                        &oid_local,
                        &oid_remote,
                        true
                    ),
                    ForcePushPorcelainVerdict::UnexpectedOutcome {
                        partial_write: true,
                        ..
                    }
                ),
                "untrimmed/malformed ref pair '{bad_pair:?}' MUST NOT be accepted"
            );
        }

        // 5. 协议完整性 fail-closed：超长单行（>16 KiB）、非 UTF-8 字节、NUL 字节、缺失 `\n` 残缺尾行
        {
            let huge_line = format!(
                "{}\nTo /tmp/bare.git\n+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222\nDone\n",
                "x".repeat(MAX_SYNC_UNBROKEN_LINE_BYTES + 128)
            );
            let mut p_huge = ForcePushPorcelainStreamParser::new();
            p_huge.push_bytes(huge_line.as_bytes());
            let s_huge = p_huge.finish();
            assert!(s_huge.oversized_line_truncated);
            assert!(matches!(
                evaluate_force_push_porcelain_summary(
                    &s_huge,
                    "refs/heads/main",
                    &oid_local,
                    &oid_remote,
                    true,
                    false,
                ),
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    partial_write: true,
                    ..
                }
            ));

            let mut non_utf8 = b"To /tmp/bare.git\n\xff\xfe\n".to_vec();
            non_utf8.extend_from_slice(
                format!("+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222\nDone\n").as_bytes(),
            );
            let mut p_utf8 = ForcePushPorcelainStreamParser::new();
            p_utf8.push_bytes(&non_utf8);
            let s_utf8 = p_utf8.finish();
            assert!(s_utf8.non_utf8_detected);
            assert!(matches!(
                evaluate_force_push_porcelain_summary(
                    &s_utf8,
                    "refs/heads/main",
                    &oid_local,
                    &oid_remote,
                    true,
                    false,
                ),
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    partial_write: true,
                    ..
                }
            ));

            let mut with_nul = b"To /tmp/bare.git\0\n".to_vec();
            with_nul.extend_from_slice(
                format!("+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222\nDone\n").as_bytes(),
            );
            let mut p_nul = ForcePushPorcelainStreamParser::new();
            p_nul.push_bytes(&with_nul);
            let s_nul = p_nul.finish();
            assert!(s_nul.nul_byte_detected);
            assert!(matches!(
                evaluate_force_push_porcelain_summary(
                    &s_nul,
                    "refs/heads/main",
                    &oid_local,
                    &oid_remote,
                    true,
                    false,
                ),
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    partial_write: true,
                    ..
                }
            ));

            let unterminated = format!(
                "To /tmp/bare.git\n+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222 (forced update)\nDone"
            );
            let mut p_unterm = ForcePushPorcelainStreamParser::new();
            p_unterm.push_bytes(unterminated.as_bytes());
            let s_unterm = p_unterm.finish();
            assert!(s_unterm.unterminated_trailing_line);
            assert!(matches!(
                evaluate_force_push_porcelain_summary(
                    &s_unterm,
                    "refs/heads/main",
                    &oid_local,
                    &oid_remote,
                    true,
                    false,
                ),
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    partial_write: true,
                    ..
                }
            ));
        }

        // 6. 真实进程级端到端验证：经包装器真实触发 >64 KiB `BoundedByteTail` 裁剪、残缺尾行与干净 >64 KiB 放行
        {
            let fx = DualCloneBareFixture::new("turret-m12-r4-c07-p106-e2e");
            let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
            let push_url = fx.origin_push_url(&fx.clone_a);

            let wrap_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-c07-p106-wrap");
            let is_windows = platform::current_platform() == PlatformTarget::Windows;
            let wrap_exe = wrap_dir.path().join(if is_windows { "git.exe" } else { "git" });
            let wrap_cfg = wrap_dir.path().join("git_inject.cfg");
            let real_git = fx.env_state.resolve_git_program(None);
            fs::write(
                &wrap_exe,
                build_cross_platform_porcelain_inject_git_binary_bytes(),
            )
            .expect("write porcelain inject wrapper");
            platform::set_executable_permissions(&wrap_exe).expect("chmod wrapper");
            fs::write(&wrap_cfg, format!("{real_git}\nextra_record_before_64k\n"))
                .expect("write inject cfg");

            let wrap_env = EnvFixState::with_prepended_path_for_test(wrap_dir.path().to_path_buf());
            let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c07-p106-e2e-d0");
            let mgr = RepoManager::new_with_data_dir(wrap_env, &d0.active_dir);
            mgr.set_git_env_overrides(fx.isolated_git_envs());

            // 6a. extra_record_before_64k：虽然 BoundedByteTail 仅剩尾部 64 KiB 单条合法记录，流式解析器仍必拦截！
            fs::write(fx.clone_a.join("app.txt"), b"p106-case-a\n").expect("write A");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p106 a"]);
            let oid_a = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
            let (handle, snap_a) = mgr
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("open repo with inject wrapper");

            let err_extra = force_push_with_lease(
                &handle,
                ForcePushWithLeaseRequest {
                    repo_id: snap_a.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url.clone(),
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_a.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_x,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r4-p106-extra-before-64k".to_string(),
                    expected_state_version: snap_a.state_version,
                },
                |_| {},
            )
            .await
            .expect_err("extra record before 64 KiB tail truncation MUST be rejected");
            assert_eq!(err_extra.code, AppErrorCode::GitCliFailed);
            let d_extra = err_extra.details.as_ref().expect("extra details");
            assert_eq!(d_extra["stdoutTruncated"], true);
            assert_eq!(d_extra["partialWrite"], true);
            assert_eq!(d_extra["totalRecordCount"], 2);
            assert_eq!(d_extra["autoRetryAllowed"], false);

            // 6b. unterminated_trailing：缺 `\n` 残缺尾行必须按 porcelainIncomplete=true fail-closed 拒绝
            fs::write(&wrap_cfg, format!("{real_git}\nunterminated_trailing\n"))
                .expect("switch cfg to unterminated_trailing");
            fs::write(fx.clone_a.join("app.txt"), b"p106-case-b\n").expect("write B");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p106 b"]);
            let oid_b = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
            let snap_b = handle.refresh_snapshot(None).await.expect("refresh B");
            let err_unterm = force_push_with_lease(
                &handle,
                ForcePushWithLeaseRequest {
                    repo_id: snap_b.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url.clone(),
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_b.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_a,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r4-p106-unterminated-tail".to_string(),
                    expected_state_version: snap_b.state_version,
                },
                |_| {},
            )
            .await
            .expect_err("unterminated trailing porcelain line MUST fail closed");
            assert_eq!(err_unterm.code, AppErrorCode::GitCliFailed);
            let d_unterm = err_unterm.details.as_ref().expect("unterm details");
            assert_eq!(d_unterm["porcelainIncomplete"], true);
            assert_eq!(d_unterm["unterminatedTrailingLine"], true);
            assert_eq!(d_unterm["autoRetryAllowed"], false);

            // 6c. oversized_line：>16 KiB 无换行超长单行必须按 porcelainIncomplete=true + oversizedLineTruncated=true fail-closed 拒绝
            fs::write(&wrap_cfg, format!("{real_git}\noversized_line\n"))
                .expect("switch cfg to oversized_line");
            fs::write(fx.clone_a.join("app.txt"), b"p106-case-c-huge\n").expect("write C");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p106 c huge"]);
            let oid_c = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
            let snap_c = handle.refresh_snapshot(None).await.expect("refresh C");
            let err_huge = force_push_with_lease(
                &handle,
                ForcePushWithLeaseRequest {
                    repo_id: snap_c.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url.clone(),
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_c.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_b,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r4-p106-oversized-line".to_string(),
                    expected_state_version: snap_c.state_version,
                },
                |_| {},
            )
            .await
            .expect_err("oversized >16 KiB porcelain line MUST fail closed");
            assert_eq!(err_huge.code, AppErrorCode::GitCliFailed);
            let d_huge = err_huge.details.as_ref().expect("huge details");
            assert_eq!(d_huge["porcelainIncomplete"], true);
            assert_eq!(d_huge["oversizedLineTruncated"], true);
            assert_eq!(d_huge["partialWrite"], true);
            assert_eq!(d_huge["autoRetryAllowed"], false);

            // 6d. clean_padding_before_64k：超过 64 KiB 干净无异常流 + 管道完整 EOF -> 精准判定成功
            fs::write(&wrap_cfg, format!("{real_git}\nclean_padding_before_64k\n"))
                .expect("switch cfg to clean_padding_before_64k");
            fs::write(fx.clone_a.join("app.txt"), b"p106-case-d\n").expect("write D");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p106 d"]);
            let oid_d = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
            let snap_d = handle.refresh_snapshot(None).await.expect("refresh D");
            let resp_clean = force_push_with_lease(
                &handle,
                ForcePushWithLeaseRequest {
                    repo_id: snap_d.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url,
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_d.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_c,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r4-p106-clean-over-64k".to_string(),
                    expected_state_version: snap_d.state_version,
                },
                |_| {},
            )
            .await
            .expect("clean >64 KiB porcelain stream with EOF MUST succeed");
            assert!(!resp_clean.rejected_non_fast_forward);
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
                oid_d
            );
            d0.assert_decoy_untouched();
        }
    });
}

#[test]
fn r3_c07_p1_15_named_remote_pre_push_hook_equals_remote_and_legacy_or_insteadof_rejection() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 0. Git 版本解析纯函数边界校验（`GIT_CONFIG_COUNT` 要求 Git >= 2.31）
        assert_eq!(parse_git_version_major_minor("git version 2.31.0"), Some((2, 31)));
        assert_eq!(
            parse_git_version_major_minor("git version 2.54.0 (Apple Git-157)"),
            Some((2, 54))
        );
        assert_eq!(
            parse_git_version_major_minor("git version 2.43.0.windows.1"),
            Some((2, 43))
        );
        assert_eq!(parse_git_version_major_minor("git version 2.30.9"), Some((2, 30)));
        assert_eq!(parse_git_version_major_minor("not-a-git-version"), None);

        let fx = DualCloneBareFixture::new("turret-m12-r4-c07-p115-named");
        let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        let push_url = fx.origin_push_url(&fx.clone_a);

        fs::write(fx.clone_a.join("app.txt"), b"p115-named-rewrite\n").expect("write");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p115 named"]);
        let oid_new = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        assert_ne!(oid_new, oid_x);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c07-p115-named-d0");
        let app_state = d0.create_app_state(fx.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open clone A");

        let hook_args_log = d0.active_dir.join("pre_push_args.log");
        let hook_args_posix = path_for_git_env(&hook_args_log)
            .to_string_lossy()
            .replace('\\', "/");
        let local_hooks_dir = fx.clone_a.join(".git").join("hooks");
        fs::create_dir_all(&local_hooks_dir).expect("mkdir local hooks");
        let pre_push_hook = local_hooks_dir.join("pre-push");

        // (a) 按 `$1 == origin` 拒绝推送的真实 pre-push Hook 精确命中并验证远端零写入
        fs::write(
            &pre_push_hook,
            format!(
                "#!/bin/sh\nprintf '%s|%s' \"$1\" \"$2\" > \"{hook_args_posix}\"\nif [ \"$1\" = \"origin\" ]; then\n  echo \"blocked named remote origin\" >&2\n  exit 1\nfi\nexit 0\n"
            ),
        )
        .expect("write rejecting pre-push hook");
        platform::set_executable_permissions(&pre_push_hook).expect("chmod pre-push");

        let hook_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_new.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p115-hook-reject-origin".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("pre-push hook matching $1 == origin MUST block force push");
        assert_eq!(hook_err.code, AppErrorCode::HookFailed);
        assert_eq!(
            fs::read_to_string(&hook_args_log).expect("read hook args log"),
            format!("origin|{push_url}"),
            "pre-push hook MUST receive $1=origin and $2=<locked_push_url>"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_x,
            "remote MUST remain untouched at oid_x when pre-push rejects"
        );

        // (b) 改为放行 Hook：成功强推时 `$1 == origin`、`$2 == <locked_url>`，且本地 `refs/remotes/origin/main` 同步推进
        fs::write(
            &pre_push_hook,
            format!("#!/bin/sh\nprintf '%s|%s' \"$1\" \"$2\" > \"{hook_args_posix}\"\nexit 0\n"),
        )
        .expect("write allowing pre-push hook");
        platform::set_executable_permissions(&pre_push_hook).expect("chmod pre-push");
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "refs/remotes/origin/main"]),
            oid_x
        );

        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let ok_resp = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap1.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_new.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p115-named-origin-ok".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect("named origin force push MUST succeed");
        assert!(!ok_resp.rejected_non_fast_forward);
        assert_eq!(
            fs::read_to_string(&hook_args_log).expect("read hook args log"),
            format!("origin|{push_url}")
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_new
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "refs/remotes/origin/main"]),
            oid_new,
            "local tracking ref refs/remotes/origin/main MUST advance after named remote force push"
        );

        // (c) 含 `=` 远端名（`team=main`）走 GIT_CONFIG_COUNT 正常锁定且 pre-push 收到 `$1 == team=main`
        fx.git_ok_in(&fx.clone_a, &["remote", "add", "team=main", &push_url]);
        fs::write(fx.clone_a.join("app.txt"), b"p115-equals-remote\n").expect("write eq");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p115 eq"]);
        let oid_eq = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        assert_ne!(oid_eq, oid_new);

        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let eq_resp = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap2.repo_id.clone(),
                remote_name: "team=main".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_eq.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_new.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p115-equals-remote-ok".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect("remote containing '=' MUST succeed via GIT_CONFIG_COUNT");
        assert!(!eq_resp.rejected_non_fast_forward);
        assert_eq!(
            fs::read_to_string(&hook_args_log).expect("read hook args log for team=main"),
            format!("team=main|{push_url}"),
            "pre-push hook MUST receive $1=team=main and $2=<locked_push_url>"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_eq
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.clone_a,
                &["rev-parse", "refs/remotes/team=main/main"],
            ),
            oid_eq
        );

        // (d) 遗留 `.git/remotes/<name>`、`.git/branches/<name>` 与 `url.<evil>.insteadOf` 均必须被拒绝
        fx.git_ok_in(&fx.clone_a, &["branch", "other", &oid_x]);
        let heads_before = fx.git_readonly_stdout_in(
            &fx.clone_a,
            &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
        );
        let remotes_dir = fx.clone_a.join(".git").join("remotes");
        let branches_dir = fx.clone_a.join(".git").join("branches");
        fs::create_dir_all(&remotes_dir).expect("mkdir .git/remotes");
        fs::create_dir_all(&branches_dir).expect("mkdir .git/branches");

        // d1. 仅在 `.git/remotes/legacy-only` 定义（不在 `.git/config` 中）-> 拒绝
        let legacy_only_file = remotes_dir.join("legacy-only");
        fs::write(
            &legacy_only_file,
            format!("URL: {push_url}\nPull: refs/heads/main:refs/heads/other\n"),
        )
        .expect("write legacy-only remote");
        let snap_d1 = handle.refresh_snapshot(None).await.expect("refresh d1");
        let legacy_only_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_d1.repo_id.clone(),
                remote_name: "legacy-only".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_eq.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_eq.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p115-legacy-only".to_string(),
                expected_state_version: snap_d1.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("legacy-only .git/remotes/<name> MUST be rejected");
        assert_eq!(legacy_only_err.code, AppErrorCode::InvalidInput);
        let d1_reason = legacy_only_err.details.as_ref().expect("details")["reason"]
            .as_str()
            .expect("d1 reason str");
        assert!(
            matches!(
                d1_reason,
                "unconfigured_remote_name"
                    | "remote_not_in_standard_git_config"
                    | "legacy_remote_file_not_allowed"
            ),
            "legacy-only .git/remotes/<name> must be rejected as unconfigured/non-standard/legacy, got {d1_reason}"
        );
        let _ = fs::remove_file(&legacy_only_file);

        // d2. 标准远端 `origin` 同名遗留 `.git/remotes/origin`（含危险 Pull:）-> 拒绝
        let legacy_origin_file = remotes_dir.join("origin");
        fs::write(
            &legacy_origin_file,
            "Pull: refs/heads/main:refs/heads/other\n",
        )
        .expect("write legacy origin remote");
        let snap_d2 = handle.refresh_snapshot(None).await.expect("refresh d2");
        let legacy_origin_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_d2.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_eq.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_eq.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p115-legacy-origin-remotes".to_string(),
                expected_state_version: snap_d2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("legacy .git/remotes/origin MUST be rejected");
        assert_eq!(legacy_origin_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            legacy_origin_err.details.as_ref().expect("details")["reason"],
            "legacy_remote_file_not_allowed"
        );
        let _ = fs::remove_file(&legacy_origin_file);

        // d3. 遗留 `.git/branches/origin` -> 拒绝
        let legacy_branch_file = branches_dir.join("origin");
        fs::write(&legacy_branch_file, format!("{push_url}\n"))
            .expect("write legacy branches/origin");
        let snap_d3 = handle.refresh_snapshot(None).await.expect("refresh d3");
        let legacy_branch_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_d3.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_eq.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_eq.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p115-legacy-origin-branches".to_string(),
                expected_state_version: snap_d3.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("legacy .git/branches/origin MUST be rejected");
        assert_eq!(legacy_branch_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            legacy_branch_err.details.as_ref().expect("details")["reason"],
            "legacy_remote_file_not_allowed"
        );
        let _ = fs::remove_file(&legacy_branch_file);

        // d4. `url.<evil>.insteadOf` 冲突重写 -> 必须拒绝且 evil bare 零写入
        let evil_bare_1 = d0.active_dir.join("evil-instead-1.git");
        let evil_bare_2 = d0.active_dir.join("evil-instead-2.git");
        fs::create_dir_all(&evil_bare_1).expect("mkdir evil 1");
        fs::create_dir_all(&evil_bare_2).expect("mkdir evil 2");
        fx.git_ok_in(&evil_bare_1, &["init", "--bare", "--template=", "-b", "main"]);
        fx.git_ok_in(&evil_bare_2, &["init", "--bare", "--template=", "-b", "main"]);
        let evil_url_1 = evil_bare_1.to_string_lossy().into_owned();
        let evil_url_2 = evil_bare_2.to_string_lossy().into_owned();

        fx.git_ok_in(
            &fx.clone_a,
            &[
                "config",
                "--local",
                &format!("url.{evil_url_1}.insteadOf"),
                &push_url,
            ],
        );
        let snap_d4a = handle.refresh_snapshot(None).await.expect("refresh d4a");
        let instead_drift_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_d4a.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_eq.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_eq.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p115-insteadof-drift".to_string(),
                expected_state_version: snap_d4a.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("url.<evil>.insteadOf drifting push URL MUST be rejected");
        assert_eq!(instead_drift_err.code, AppErrorCode::StaleState);
        assert_eq!(
            instead_drift_err.details.as_ref().expect("details")["reason"],
            "push_url_drifted"
        );

        fx.git_ok_in(
            &fx.clone_a,
            &[
                "config",
                "--local",
                &format!("url.{evil_url_2}.insteadOf"),
                &evil_url_1,
            ],
        );
        let snap_d4b = handle.refresh_snapshot(None).await.expect("refresh d4b");
        let instead_chain_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_d4b.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: evil_url_1,
                local_branch: "main".to_string(),
                expected_local_oid: oid_eq.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_eq,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p115-insteadof-chain".to_string(),
                expected_state_version: snap_d4b.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("chained url.<evil2>.insteadOf MUST be rejected");
        assert_eq!(instead_chain_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            instead_chain_err.details.as_ref().expect("details")["reason"],
            "push_url_subject_to_url_rewrite"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.clone_a,
                &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
            ),
            heads_before,
            "all local heads MUST remain untouched after legacy/insteadOf rejections"
        );
        assert!(
            fx.git_readonly_stdout_in(&evil_bare_1, &["for-each-ref"]).is_empty()
                && fx.git_readonly_stdout_in(&evil_bare_2, &["for-each-ref"]).is_empty(),
            "evil bare repos MUST receive zero writes"
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c07_p1_15_git_spy_audits_all_force_push_readonly_probes_and_locked_push_argv() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = DualCloneBareFixture::new("turret-m12-r3-c07-p115-spy");
        let oid_x = fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        let push_url = fx.origin_push_url(&fx.clone_a);

        fs::write(fx.clone_a.join("app.txt"), b"p115-spy-rewrite\n").expect("write");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: p115"]);
        let oid_new = fx.git_readonly_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);

        let spy_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-c07-p115-git-spy");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let spy_exe = spy_dir.path().join(if is_windows { "git.exe" } else { "git" });
        let spy_log = spy_dir.path().join("spy.jsonl");
        let real_git = fx.env_state.resolve_git_program(None);
        fs::write(&spy_exe, build_cross_platform_git_spy_binary_bytes()).expect("write spy exe");
        platform::set_executable_permissions(&spy_exe).expect("chmod spy exe");
        fs::write(
            spy_dir.path().join("git_spy.cfg"),
            format!("{real_git}\n{}\n", spy_log.display()),
        )
        .expect("write git_spy.cfg");

        let spy_env = EnvFixState::with_prepended_path_for_test(spy_dir.path().to_path_buf());
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c07-p115-d0");
        let mgr = RepoManager::new_with_data_dir(spy_env, &d0.active_dir);
        mgr.set_git_env_overrides(fx.isolated_git_envs());
        let (handle, snap0) = mgr
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open repo with git spy");

        // 清空打开阶段日志，专测 force_push_with_lease 执行期间的全部 Git 子进程调用！
        let _ = fs::write(&spy_log, b"");

        let resp = force_push_with_lease(
            &handle,
            ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_new.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p115-spy-fpush".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect("force push under git spy must succeed");
        assert!(!resp.rejected_non_fast_forward);

        let log_raw = fs::read_to_string(&spy_log).expect("read spy log");
        let records: Vec<serde_json::Value> = log_raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("parse spy jsonl"))
            .collect();
        assert!(!records.is_empty(), "git spy must have recorded force push commands");

        let mut push_invocations = 0usize;
        let mut readonly_probe_count = 0usize;

        for rec in &records {
            let argv: Vec<String> = rec["argv"]
                .as_array()
                .expect("argv array")
                .iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect();
            let is_push = argv.iter().any(|a| a == "push");
            if is_push {
                push_invocations += 1;
                let push_pos = argv
                    .iter()
                    .position(|a| a == "push")
                    .expect("push argv must contain 'push'");
                let pre_push = &argv[..push_pos];
                let mirror_idx = pre_push
                    .windows(2)
                    .position(|w| w[0] == "-c" && w[1] == "remote.origin.mirror=false")
                    .expect("git push MUST inject -c remote.origin.mirror=false before push");
                let has_clear_pushurl = pre_push
                    .windows(2)
                    .any(|w| w[0] == "-c" && w[1] == "remote.origin.pushurl=");
                assert!(
                    !has_clear_pushurl,
                    "without pre-existing pushurl, git push MUST NOT emit Git 2.46+-only empty pushurl=: {argv:?}"
                );
                let locked_pushurl_kv = format!("remote.origin.pushurl={push_url}");
                let set_pushurl_idx = pre_push
                    .windows(2)
                    .position(|w| w[0] == "-c" && w[1] == locked_pushurl_kv)
                    .expect("git push MUST inject -c remote.origin.pushurl=<locked_url> before push");
                assert!(
                    mirror_idx < set_pushurl_idx && set_pushurl_idx < push_pos,
                    "locked pushurl override MUST precede push: {argv:?}"
                );
                let dash_pos = argv
                    .iter()
                    .position(|a| a == "--")
                    .expect("push must contain '--'");
                assert_eq!(
                    argv.get(dash_pos + 1).map(String::as_str),
                    Some("origin"),
                    "actual git push MUST preserve named remote 'origin' while locking pushurl: {argv:?}"
                );
                assert_eq!(
                    argv.get(dash_pos + 2).map(String::as_str),
                    Some(format!("{oid_new}^{{commit}}:refs/heads/main").as_str()),
                    "actual git push MUST use disambiguated <oid>^{{commit}} source refspec: {argv:?}"
                );
                assert!(argv.contains(&format!("--force-with-lease=refs/heads/main:{oid_x}")));
            } else {
                // 除 push 外全部为只读探针/扫描命令，必须显式设置 GIT_OPTIONAL_LOCKS=0 与 --no-optional-locks 且受 D0 隔离！
                readonly_probe_count += 1;
                assert_eq!(
                    rec["optionalLocks"], "0",
                    "every readonly probe in c07 MUST execute with GIT_OPTIONAL_LOCKS=0: {argv:?}"
                );
                assert!(
                    argv.iter().any(|a| a == "--no-optional-locks"),
                    "every readonly probe in c07 MUST pass --no-optional-locks: {argv:?}"
                );
                assert_eq!(rec["nosystem"], "1");
            }
        }
        assert_eq!(push_invocations, 1, "must invoke git push exactly once");
        assert!(
            readonly_probe_count >= 5,
            "expected multiple audited readonly probes during force push, got {readonly_probe_count}"
        );
        d0.assert_decoy_untouched();
    });
}
