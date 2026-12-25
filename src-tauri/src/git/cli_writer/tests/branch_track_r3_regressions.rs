//! F1 + F2a 第三轮全量收口真实 Git 回归测试（R2-P0-01、R2-P1-01~07、R2-P2-02、R2-P2-05）。
//! 严守隔离红线：独立临时根、受控隔离 Git 配置、隔离应用数据目录、零平台 `#[cfg]`、运行时 Builder（无 Tokio 宏）。

use super::branch_track_upstream::{
    local_branch_exists, probe_branch_upstream_full_ref, probe_local_config_optional,
    RemoteTrackingFixture,
};
use super::*;
use crate::git::cli_writer::write_errors::detect_external_lock_from_stderr_with_common_dir;

/// 严格只读查询本地配置键的全部值（`--get-all --null` 协议无损解析，保留空值与原始空白，退出码 1 返回空 Vec，其他错误直接 panic 防假绿，R3-P0-01）
pub(super) fn probe_local_config_all(repo: &TempGitRepo, key: &str) -> Vec<String> {
    let isolated_envs = repo.isolated_git_envs();
    let out = build_isolated_test_git_cmd(
        &repo.env_state,
        repo.path(),
        &["config", "--local", "--get-all", "--null", "--", key],
        &isolated_envs,
    )
    .output()
    .expect("run git config --local --get-all");
    if out.status.success() {
        return parse_git_config_get_all_null_output(&out.stdout).unwrap_or_else(|err| {
            panic!("invalid git config --local --get-all --null output for '{key}': {err}")
        });
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(1) && out.stdout.is_empty() && stderr.is_empty() {
        return Vec::new();
    }
    panic!(
        "unexpected git config --local --get-all error for '{key}': status={:?}, stderr={stderr}",
        out.status.code()
    );
}

#[test]
fn f1_r2_p0_01_preserves_preexisting_branch_config_and_multi_value_merge_and_safe_rollback() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r2-p0-01");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-r2-p0-01-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R2-P0-01");

        // 1) 主反例：无本地分支 refs/heads/topic，但预存 branch.topic.remote=old 与双值 branch.topic.merge
        fx.repo
            .git_ok(&["config", "--local", "branch.topic.remote", "old"]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "branch.topic.merge",
            "refs/heads/legacy-a",
        ]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "branch.topic.merge",
            "refs/heads/legacy-b",
        ]);

        let err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "topic".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p0-01-preexisting".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect_err("preexisting branch config must be rejected before creating branch");

        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err.details.as_ref().expect("details")["reason"],
            serde_json::json!("preexisting_branch_tracking_config")
        );
        assert!(!local_branch_exists(&fx.repo, "topic"));
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.topic.remote"),
            vec!["old".to_string()],
            "preexisting branch.topic.remote=old must remain untouched"
        );
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.topic.merge"),
            vec![
                "refs/heads/legacy-a".to_string(),
                "refs/heads/legacy-b".to_string()
            ],
            "all preexisting multi-value branch.topic.merge entries must remain untouched"
        );

        // 2) 写完 remote 后、写 merge 前外部改写了 branch.topic-ext.remote 并塞入多值 merge（触发退出码 5）：
        // 安全回滚严禁使用 --unset-all 误删外部新值，必须保留现场并如实报告 partialWrite=true
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let env_state = fx.repo.env_state.clone();
        let repo_path = fx.repo.path().to_path_buf();
        let iso_envs = fx.repo.isolated_git_envs();
        let tamper_hook: BranchCreatePreWriteHook = Arc::new(move || {
            for args in [
                &[
                    "config",
                    "--local",
                    "branch.topic-ext.remote",
                    "external-owner",
                ][..],
                &[
                    "config",
                    "--local",
                    "--add",
                    "branch.topic-ext.merge",
                    "refs/heads/ext-1",
                ][..],
                &[
                    "config",
                    "--local",
                    "--add",
                    "branch.topic-ext.merge",
                    "refs/heads/ext-2",
                ][..],
            ] {
                let out = build_isolated_test_git_cmd(&env_state, &repo_path, args, &iso_envs)
                    .output()
                    .expect("inject external config tamper");
                assert!(out.status.success(), "inject tamper config {args:?}");
            }
        });

        let tamper_err = branch_create_with_hooks(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "topic-ext".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p0-01-tamper".to_string(),
                expected_state_version: snap1.state_version,
            },
            None,
            BranchCreateTestHooks {
                after_remote_config_hook: Some(tamper_hook),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("multi-value merge conflict must fail");

        let tamper_details = tamper_err.details.as_ref().expect("tamper details");
        assert_eq!(tamper_details["partialWrite"], serde_json::json!(true));
        assert_eq!(tamper_details["rolledBack"], serde_json::json!(false));
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.topic-ext.remote"),
            vec!["external-owner".to_string()],
            "external remote value must never be deleted by rollback"
        );
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.topic-ext.merge"),
            vec![
                "refs/heads/ext-1".to_string(),
                "refs/heads/ext-2".to_string()
            ],
            "external multi-value merge must remain intact"
        );

        // 3) 写完 remote 后，merge 因外部写入多值失败，但 remote 仍唯一等于本次写入值 origin：
        // 精确条件撤销仅清理归属本次操作的 remote，绝不删除外部写入的 merge 且如实报告 partialWrite=true
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let env_state2 = fx.repo.env_state.clone();
        let repo_path2 = fx.repo.path().to_path_buf();
        let iso_envs2 = fx.repo.isolated_git_envs();
        let merge_only_hook: BranchCreatePreWriteHook = Arc::new(move || {
            for val in ["refs/heads/keep-1", "refs/heads/keep-2"] {
                let out = build_isolated_test_git_cmd(
                    &env_state2,
                    &repo_path2,
                    &["config", "--local", "--add", "branch.topic-own.merge", val],
                    &iso_envs2,
                )
                .output()
                .expect("inject external merge values");
                assert!(out.status.success());
            }
        });

        let own_err = branch_create_with_hooks(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "topic-own".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p0-01-owned-rollback".to_string(),
                expected_state_version: snap2.state_version,
            },
            None,
            BranchCreateTestHooks {
                after_remote_config_hook: Some(merge_only_hook),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("merge failure must return error");

        assert!(
            probe_local_config_all(&fx.repo, "branch.topic-own.remote").is_empty(),
            "owned single remote value written by this op should be cleanly rolled back"
        );
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.topic-own.merge"),
            vec![
                "refs/heads/keep-1".to_string(),
                "refs/heads/keep-2".to_string()
            ],
            "external merge entries must remain intact"
        );
        let own_details = own_err.details.as_ref().expect("own details");
        assert_eq!(own_details["partialWrite"], serde_json::json!(true));
        assert_eq!(own_details["rolledBack"], serde_json::json!(false));
    });
}

/// 共享验证辅助：在指定对象格式（SHA-1 40 位或 SHA-256 64 位）下验证 `<oid>^{commit}` 绝不被同名诱饵本地分支劫持（R2-P1-01 / R3-P2-03）
fn run_oid_start_point_never_hijacked_case(
    format_label: &str,
    extra_init: Option<&str>,
    expected_oid_len: usize,
) {
    let rt = build_test_rt();
    rt.block_on(async {
        let guard = ExclusiveTempDir::new_or_panic(&format!("turret-r2-p1-01-{format_label}"));
        let repo_dir = guard.path().join("repo");
        let bare_dir = guard.path().join("bare");
        let home_dir = guard.path().join("iso-home");
        let xdg_dir = guard.path().join("iso-xdg");
        let empty_cfg = guard.path().join("empty.gitconfig");
        fs::create_dir_all(&repo_dir).expect("create repo_dir");
        fs::create_dir_all(&bare_dir).expect("create bare_dir");
        fs::create_dir_all(&home_dir).expect("create home_dir");
        fs::create_dir_all(&xdg_dir).expect("create xdg_dir");
        fs::write(&empty_cfg, b"").expect("create empty.gitconfig");
        let env_state = EnvFixState::new();
        let iso_envs = vec![
            (OsString::from("HOME"), path_for_git_env(&home_dir)),
            (OsString::from("USERPROFILE"), path_for_git_env(&home_dir)),
            (OsString::from("XDG_CONFIG_HOME"), path_for_git_env(&xdg_dir)),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                path_for_git_env(&empty_cfg),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                path_for_git_env(&empty_cfg),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (OsString::from("GIT_ATTR_NOSYSTEM"), OsString::from("1")),
            (
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1700000000 +0000"),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1700000000 +0000"),
            ),
        ];

        let run_git = |cwd: &Path, args: &[&str]| -> std::process::Output {
            build_isolated_test_git_cmd(&env_state, cwd, args, &iso_envs)
                .output()
                .expect("run git")
        };

        let mut init_args = vec!["init", "--template=", "-b", "main"];
        if let Some(fmt_arg) = extra_init {
            init_args.push(fmt_arg);
        }
        let init_out = run_git(&repo_dir, &init_args);
        assert!(
            init_out.status.success(),
            "git init ({format_label}) must succeed without silent skip: {}",
            String::from_utf8_lossy(&init_out.stderr)
        );

        let mut bare_init_args = vec!["init", "--bare"];
        if let Some(fmt_arg) = extra_init {
            bare_init_args.push(fmt_arg);
        }
        let bare_init_out = run_git(&bare_dir, &bare_init_args);
        assert!(
            bare_init_out.status.success(),
            "git init --bare ({format_label}) must succeed: {}",
            String::from_utf8_lossy(&bare_init_out.stderr)
        );

        for cfg in [
            &["config", "--local", "user.name", "Turret Test"][..],
            &["config", "--local", "user.email", "test@turret.local"][..],
            &["config", "--local", "commit.gpgsign", "false"][..],
        ] {
            assert!(run_git(&repo_dir, cfg).status.success());
        }

        // 提交 A（目标提交）
        fs::write(repo_dir.join("target.txt"), b"commit A payload\n").expect("write A");
        assert!(run_git(&repo_dir, &["add", "target.txt"]).status.success());
        assert!(run_git(&repo_dir, &["commit", "-m", "commit A"])
            .status
            .success());
        let commit_a = String::from_utf8_lossy(&run_git(&repo_dir, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        assert_eq!(
            commit_a.len(),
            expected_oid_len,
            "{format_label}: commit_a OID length must be {expected_oid_len}"
        );
        assert!(commit_a.bytes().all(|b| b.is_ascii_hexdigit()));

        // 提交 B（诱饵提交）
        fs::write(repo_dir.join("target.txt"), b"commit B decoy payload\n").expect("write B");
        assert!(run_git(&repo_dir, &["add", "target.txt"]).status.success());
        assert!(run_git(&repo_dir, &["commit", "-m", "commit B"])
            .status
            .success());
        let commit_b = String::from_utf8_lossy(&run_git(&repo_dir, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        assert_eq!(
            commit_b.len(),
            expected_oid_len,
            "{format_label}: commit_b OID length must be {expected_oid_len}"
        );
        assert_ne!(commit_a, commit_b);

        // 先将 commit_a 推送到远端 refs/heads/feat-oid 并 fetch（避免下方创建的同名诱饵分支影响测试夹具自身的 git push）
        let bare_url = bare_dir.to_string_lossy().into_owned();
        assert!(run_git(&repo_dir, &["remote", "add", "origin", &bare_url])
            .status
            .success());
        assert!(run_git(
            &repo_dir,
            &[
                "push",
                "origin",
                &format!("{commit_a}^{{commit}}:refs/heads/feat-oid"),
            ]
        )
        .status
        .success());
        assert!(run_git(&repo_dir, &["fetch", "origin"]).status.success());
        let remote_oid_check = String::from_utf8_lossy(
            &run_git(&repo_dir, &["rev-parse", "refs/remotes/origin/feat-oid"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(
            remote_oid_check, commit_a,
            "fixture sanity: refs/remotes/origin/feat-oid must point to commit_a"
        );

        // 创建与 commit_a 40/64 位 OID 完全同名的本地分支，指向诱饵 commit_b！
        assert!(run_git(&repo_dir, &["branch", &commit_a, &commit_b])
            .status
            .success());

        let data_dir = guard.path().join("app-data");
        fs::create_dir_all(&data_dir).expect("create app-data");
        let mgr = RepoManager::new_with_data_dir(env_state.clone(), &data_dir);
        mgr.set_git_env_overrides(iso_envs.clone());
        let (handle, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo for R2-P1-01");

        // 1) F2a 普通路径：传裸 OID（checkout=true 与 false）
        for (suffix, checkout_after_create) in [("f2a-stay", false), ("f2a-co", true)] {
            assert!(run_git(&repo_dir, &["checkout", "main"]).status.success());
            let snap = handle.refresh_snapshot(None).await.expect("refresh");
            let bname = format!("feat/{format_label}-{suffix}");
            let res = branch_create(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: bname.clone(),
                    start_point: Some(commit_a.clone()),
                    checkout_after_create,
                    track_upstream: false,
                    operation_id: format!("op-p1-01-{format_label}-{suffix}"),
                    expected_state_version: snap.state_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{format_label} {suffix} must succeed: {e:?}"));

            let actual_oid = String::from_utf8_lossy(
                &run_git(&repo_dir, &["rev-parse", &format!("refs/heads/{bname}")]).stdout,
            )
            .trim()
            .to_string();
            assert_eq!(actual_oid.len(), expected_oid_len);
            assert_eq!(
                actual_oid, commit_a,
                "{format_label} {suffix}: branch must point to commit_a, not hijacked commit_b"
            );
            if checkout_after_create {
                assert_eq!(res.snapshot.head_oid.as_deref(), Some(commit_a.as_str()));
                assert_eq!(res.snapshot.head_branch.as_deref(), Some(bname.as_str()));
            }
        }

        // 2) F1 跟踪路径：远端分支指向 commit_a 且存在同名本地分支指向 commit_b（checkout=true 与 false）
        for (suffix, checkout_after_create) in [("f1-stay", false), ("f1-co", true)] {
            assert!(run_git(&repo_dir, &["checkout", "main"]).status.success());
            let snap = handle.refresh_snapshot(None).await.expect("refresh");
            let bname = format!("feat/{format_label}-{suffix}");
            let res = branch_create(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: bname.clone(),
                    start_point: Some("refs/remotes/origin/feat-oid".to_string()),
                    checkout_after_create,
                    track_upstream: true,
                    operation_id: format!("op-p1-01-{format_label}-{suffix}"),
                    expected_state_version: snap.state_version,
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{format_label} {suffix} must succeed: {e:?}"));

            let actual_oid = String::from_utf8_lossy(
                &run_git(&repo_dir, &["rev-parse", &format!("refs/heads/{bname}")]).stdout,
            )
            .trim()
            .to_string();
            assert_eq!(actual_oid.len(), expected_oid_len);
            assert_eq!(
                actual_oid, commit_a,
                "{format_label} {suffix}: tracked branch must point to commit_a, not hijacked commit_b"
            );
            if checkout_after_create {
                assert_eq!(res.snapshot.head_oid.as_deref(), Some(commit_a.as_str()));
            }
        }
    });
}

#[test]
fn f1_f2a_r2_p1_01_oid_start_point_never_hijacked_by_same_name_branch_sha1() {
    run_oid_start_point_never_hijacked_case("sha1", None, 40);
}

#[test]
fn f1_f2a_r2_p1_01_oid_start_point_never_hijacked_by_same_name_branch_sha256() {
    run_oid_start_point_never_hijacked_case("sha256", Some("--object-format=sha256"), 64);
}

#[test]
fn f1_r2_p1_02_post_write_verification_rejects_deleted_or_symbolic_upstream_ref() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r2-p1-02");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-r2-p1-02-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, _) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R2-P1-02");

        let hooks_dir = handle.common_dir().join("hooks");
        fs::create_dir_all(&hooks_dir).expect("create hooks dir");
        let post_checkout_hook = hooks_dir.join("post-checkout");

        // 1) 成功退出的 post-checkout Hook 删除目标远端引用 -> 写后核验必须检出并报错
        fs::write(
            &post_checkout_hook,
            "#!/bin/sh\ngit update-ref -d refs/remotes/origin/feature/login\nexit 0\n",
        )
        .expect("write post-checkout deleting remote ref");
        platform::set_executable_permissions(&post_checkout_hook).expect("chmod post-checkout");

        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let del_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/hook-deleted-upstream".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-r2-p1-02-deleted".to_string(),
                expected_state_version: snap1.state_version,
            },
            None,
        )
        .await
        .expect_err("deleted upstream ref during post-checkout hook must fail verification");

        assert_eq!(del_err.code, AppErrorCode::StaleState);
        let del_details = del_err.details.as_ref().expect("details");
        assert_eq!(
            del_details["reason"],
            serde_json::json!("post_write_tracking_verification_failed")
        );
        assert_eq!(del_details["upstreamRefValid"], serde_json::json!(false));
        assert_eq!(del_details["upstreamRefState"], serde_json::json!("missing"));

        // 恢复远端引用并切回 main
        fx.repo.git_ok(&["checkout", "main"]);
        fx.repo.git_ok(&[
            "update-ref",
            "refs/remotes/origin/feature/login",
            &fx.remote_feature_oid,
        ]);

        // 2) 成功退出的 post-checkout Hook 把目标远端引用替换为符号引用 -> 写后核验必须检出并报错
        fs::write(
            &post_checkout_hook,
            "#!/bin/sh\ngit symbolic-ref refs/remotes/origin/feature/login refs/remotes/origin/main\nexit 0\n",
        )
        .expect("write post-checkout swapping to symref");
        platform::set_executable_permissions(&post_checkout_hook).expect("chmod post-checkout");

        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let sym_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/hook-symbolic-upstream".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-r2-p1-02-symbolic".to_string(),
                expected_state_version: snap2.state_version,
            },
            None,
        )
        .await
        .expect_err("symbolic upstream ref during post-checkout hook must fail verification");

        assert_eq!(sym_err.code, AppErrorCode::StaleState);
        let sym_details = sym_err.details.as_ref().expect("details");
        assert_eq!(
            sym_details["reason"],
            serde_json::json!("post_write_tracking_verification_failed")
        );
        assert_eq!(sym_details["upstreamRefValid"], serde_json::json!(false));
        assert_eq!(sym_details["upstreamRefState"], serde_json::json!("symbolic"));
    });
}

#[test]
fn f1_r2_p1_03_04_negative_source_refspec_and_forward_mapping_order_check() {
    // 1) 纯函数单测验证负向规则仅针对源引用 + 正向规则按声明顺序验证
    let raw_cfg = concat!(
        "remote.team.fetch\n+refs/heads/*:refs/remotes/team/*\0",
        "remote.team.fetch\n^refs/remotes/team/sub/*\0",
        "remote.team/sub.fetch\n+refs/heads/*:refs/remotes/team/sub/*\0",
        "remote.origin.fetch\n+refs/heads/*:refs/remotes/origin/*\0",
        "remote.origin.fetch\n+refs/heads/main:refs/remotes/origin/alias\0",
    );
    let parsed = parse_remote_fetch_refspecs_from_config_null(raw_cfg.as_bytes());
    let remotes = vec![
        "team".to_string(),
        "team/sub".to_string(),
        "origin".to_string(),
    ];

    // R2-P1-03：^refs/remotes/team/sub/* 不匹配源引用 refs/heads/sub/main，故 team 与 team/sub 仍重叠歧义
    let overlap_err = resolve_unique_fetch_mapping("refs/remotes/team/sub/main", &remotes, &parsed)
        .expect_err("negative refspec matching local dst must not exclude team");
    assert_eq!(overlap_err.code, AppErrorCode::InvalidInput);

    // R2-P1-04：正向规则先命中 +refs/heads/*:refs/remotes/origin/* -> refs/remotes/origin/main != alias
    let origin_specs = parsed.get("origin").expect("origin specs");
    assert_eq!(
        resolve_forward_tracking_ref("refs/heads/main", origin_specs).as_deref(),
        Some("refs/remotes/origin/main")
    );
    let alias_err = resolve_unique_fetch_mapping("refs/remotes/origin/alias", &remotes, &parsed)
        .expect_err("forward mapping mismatch for origin/alias must be rejected");
    assert_eq!(alias_err.code, AppErrorCode::InvalidInput);

    // 2) 真实隔离 Git 集成验证
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r2-p1-03-04");
        let bare_url = fx._bare_dir.path().to_string_lossy().into_owned();

        // A) R2-P1-03 反例：team 带错误目标负向 ^refs/remotes/team/sub/* + team/sub
        fx.repo.git_ok(&["remote", "add", "team", &bare_url]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "remote.team.fetch",
            "^refs/remotes/team/sub/*",
        ]);
        fx.repo
            .git_ok(&["config", "--local", "remote.team/sub.url", &bare_url]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "remote.team/sub.fetch",
            "+refs/heads/*:refs/remotes/team/sub/*",
        ]);
        fx.repo.git_ok(&["fetch", "team/sub"]);

        // B) R2-P1-04 反例：origin 追加同源第二目标 +refs/heads/main:refs/remotes/origin/alias
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "remote.origin.fetch",
            "+refs/heads/main:refs/remotes/origin/alias",
        ]);
        fx.repo
            .git_ok(&["update-ref", "refs/remotes/origin/alias", &fx.main_oid]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-r2-p1-03-04-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R2-P1-03/04");

        // R2-P1-03 反例拒绝
        let err_neg = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/r2-p1-03-ambig".to_string(),
                start_point: Some("refs/remotes/team/sub/main".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p1-03-ambig".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect_err("team with dst-pattern negative refspec still overlaps team/sub");
        assert_eq!(err_neg.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "feat/r2-p1-03-ambig"));

        // R2-P1-04 反例写前拒绝且零变更
        let err_fwd = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/r2-p1-04-alias".to_string(),
                start_point: Some("refs/remotes/origin/alias".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p1-04-alias".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("origin/alias forward mapping resolves to origin/main and must be rejected");
        assert_eq!(err_fwd.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "feat/r2-p1-04-alias"));
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feat/r2-p1-04-alias.remote"),
            None
        );

        // R2-P1-03 正例：改用真正排除源引用的 ^refs/heads/sub/* 后唯一命中 team/sub 并成功
        fx.repo
            .git_ok(&["config", "--local", "--unset-all", "remote.team.fetch"]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "remote.team.fetch",
            "+refs/heads/*:refs/remotes/team/*",
        ]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "remote.team.fetch",
            "^refs/heads/sub/*",
        ]);

        let snap_ok = handle.refresh_snapshot(None).await.expect("refresh");
        let ok_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/r2-p1-03-unique".to_string(),
                start_point: Some("refs/remotes/team/sub/main".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p1-03-unique".to_string(),
                expected_state_version: snap_ok.state_version,
            },
            None,
        )
        .await
        .expect("source negative refspec ^refs/heads/sub/* uniquely matches team/sub");
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feat/r2-p1-03-unique").as_deref(),
            Some("refs/remotes/team/sub/main")
        );
        assert!(ok_res.snapshot.state_version > snap_ok.state_version);
    });
}

#[test]
fn f1_r2_p1_05_rollback_refuses_to_delete_branch_checked_out_in_linked_worktree() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r2-p1-05");
        let wt_guard = ExclusiveTempDir::new_or_panic("turret-r2-p1-05-wt");
        let wt_dir = wt_guard.path().join("linked-wt");
        let wt_dir_str = wt_dir.to_string_lossy().into_owned();
        fx.repo
            .git_ok(&["worktree", "add", "--detach", &wt_dir_str, "HEAD"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-r2-p1-05-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R2-P1-05");

        let config_lock_path = handle.common_dir().join("config.lock");
        let env_state = fx.repo.env_state.clone();
        let iso_envs = fx.repo.isolated_git_envs();
        let wt_path_for_hook = wt_dir.clone();
        let lock_for_hook = config_lock_path.clone();

        // 在未检出建分支成功之后、写上游配置之前：
        // 1) 让 linked worktree 检出新建分支；
        // 2) 放置 common_dir/config.lock 导致上游配置写入失败从而触发自动回滚。
        let hook: BranchCreatePreWriteHook = Arc::new(move || {
            let co_out = build_isolated_test_git_cmd(
                &env_state,
                &wt_path_for_hook,
                &["checkout", "feat/occupied-by-wt"],
                &iso_envs,
            )
            .output()
            .expect("linked worktree checkout newly created branch");
            assert!(
                co_out.status.success(),
                "linked worktree checkout failed: {}",
                String::from_utf8_lossy(&co_out.stderr)
            );
            fs::write(&lock_for_hook, b"r2-p1-05-config-lock").expect("write config.lock");
        });

        let err = branch_create_with_hooks(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/occupied-by-wt".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p1-05".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
            BranchCreateTestHooks {
                post_branch_create_hook: Some(hook),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("config.lock must fail upstream config");

        assert_eq!(err.code, AppErrorCode::ExternalLock);
        assert!(
            config_lock_path.exists(),
            "external config.lock must remain"
        );
        assert!(
            local_branch_exists(&fx.repo, "feat/occupied-by-wt"),
            "branch checked out in linked worktree must NEVER be deleted by rollback"
        );
        let wt_head = String::from_utf8_lossy(
            &build_isolated_test_git_cmd(
                &fx.repo.env_state,
                &wt_dir,
                &["symbolic-ref", "HEAD"],
                &fx.repo.isolated_git_envs(),
            )
            .output()
            .expect("probe linked wt HEAD")
            .stdout,
        )
        .trim()
        .to_string();
        assert_eq!(wt_head, "refs/heads/feat/occupied-by-wt");

        let details = err.details.as_ref().expect("details");
        assert_eq!(details["partialWrite"], serde_json::json!(true));
        assert_eq!(details["rolledBack"], serde_json::json!(false));
        assert_eq!(details["branchExists"], serde_json::json!(true));
        assert!(
            details["rollbackBlockedReason"]
                .as_str()
                .is_some_and(|s| s.starts_with("branch_occupied_by_worktree:")),
            "must record worktree occupation rollback block reason: {details:?}"
        );

        fs::remove_file(&config_lock_path).expect("cleanup config.lock");
    });
}

#[test]
fn f1_r2_p1_06_cancel_after_branch_create_uses_independent_probe_and_never_misreports_rollback() {
    // 1) 纯函数核验：任何探针失败都不得被吞为「已回滚」，必须返回 state_unknown + partial_write
    let unknown_verdict = classify_final_tracking_failure(
        true,
        true,
        &FinalProbeState::ProbeFailed("cancelled or io error".to_string()),
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedPresent(false),
        &FinalProbeState::ConfirmedPresent(false),
        false,
    );
    assert!(unknown_verdict.state_unknown);
    assert!(unknown_verdict.partial_write);
    assert!(!unknown_verdict.rolled_back);
    assert_eq!(
        unknown_verdict.reason,
        "upstream_config_failed_state_unknown"
    );

    // 2) 真实隔离 Git 测试：建分支成功后立即取消令牌
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r2-p1-06");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-r2-p1-06-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R2-P1-06");

        // 场景 A：checkout_after_create = true，建分支检出后取消 -> 绝不误报 rolled_back，必须如实报告 partialWrite=true 且 branchExists=true
        let cancel_co = CancellationToken::new();
        let cancel_co_hook = cancel_co.clone();
        let err_co = branch_create_with_hooks(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/cancel-after-co".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-r2-p1-06-co".to_string(),
                expected_state_version: snap0.state_version,
            },
            Some(&cancel_co),
            BranchCreateTestHooks {
                post_branch_create_hook: Some(Arc::new(move || {
                    cancel_co_hook.cancel();
                })),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("cancel after checkout must return error");

        assert_eq!(err_co.code, AppErrorCode::Cancelled);
        assert!(local_branch_exists(&fx.repo, "feat/cancel-after-co"));
        let details_co = err_co.details.as_ref().expect("details_co");
        assert_eq!(details_co["partialWrite"], serde_json::json!(true));
        assert_eq!(details_co["rolledBack"], serde_json::json!(false));
        assert_eq!(details_co["branchExists"], serde_json::json!(true));
        assert_eq!(details_co["headChanged"], serde_json::json!(true));
        assert_eq!(
            details_co["reason"],
            serde_json::json!("upstream_config_failed_partial_write")
        );

        // 切回 main，测试场景 B：checkout_after_create = false，建分支后被外部改为另一提交 + 触发取消 ->
        // 回滚被安全跳过，独立未取消探针查到分支仍存在，绝不误报 rolled_back
        fx.repo.git_ok(&["checkout", "main"]);
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let cancel_blocked = CancellationToken::new();
        let cancel_blocked_hook = cancel_blocked.clone();
        let env_state = fx.repo.env_state.clone();
        let repo_path = fx.repo.path().to_path_buf();
        let iso_envs = fx.repo.isolated_git_envs();
        let main_oid = fx.main_oid.clone();
        let err_blocked = branch_create_with_hooks(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/cancel-unrollbackable".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p1-06-blocked".to_string(),
                expected_state_version: snap1.state_version,
            },
            Some(&cancel_blocked),
            BranchCreateTestHooks {
                post_branch_create_hook: Some(Arc::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &env_state,
                        &repo_path,
                        &[
                            "update-ref",
                            "refs/heads/feat/cancel-unrollbackable",
                            &main_oid,
                        ],
                        &iso_envs,
                    )
                    .output()
                    .expect("external update-ref");
                    assert!(out.status.success());
                    cancel_blocked_hook.cancel();
                })),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("cancel with externally modified branch must fail");

        assert_eq!(err_blocked.code, AppErrorCode::Cancelled);
        assert!(
            local_branch_exists(&fx.repo, "feat/cancel-unrollbackable"),
            "externally modified branch must remain on disk"
        );
        let details_blk = err_blocked.details.as_ref().expect("details_blk");
        assert_eq!(details_blk["partialWrite"], serde_json::json!(true));
        assert_eq!(details_blk["rolledBack"], serde_json::json!(false));
        assert_eq!(details_blk["branchExists"], serde_json::json!(true));
        assert_eq!(
            details_blk["reason"],
            serde_json::json!("upstream_config_failed_partial_write")
        );

        // 场景 C：checkout_after_create = false，建分支后仅触发取消（无占用无改写）->
        // 独立未取消回滚真正删掉未检出分支，且独立终态探针确认磁盘真实无该分支，终态反馈与磁盘完全一致
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let cancel_clean = CancellationToken::new();
        let cancel_clean_hook = cancel_clean.clone();
        let err_clean = branch_create_with_hooks(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/cancel-clean-rollback".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p1-06-clean".to_string(),
                expected_state_version: snap2.state_version,
            },
            Some(&cancel_clean),
            BranchCreateTestHooks {
                post_branch_create_hook: Some(Arc::new(move || {
                    cancel_clean_hook.cancel();
                })),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("cancel after non-checkout create must return Cancelled");

        assert_eq!(err_clean.code, AppErrorCode::Cancelled);
        assert!(
            !local_branch_exists(&fx.repo, "feat/cancel-clean-rollback"),
            "independent uncancelled rollback must actually remove unpicked branch"
        );
        let details_clean = err_clean.details.as_ref().expect("details_clean");
        assert_eq!(details_clean["rolledBack"], serde_json::json!(true));
        assert_eq!(details_clean["partialWrite"], serde_json::json!(false));
        assert_eq!(details_clean["branchExists"], serde_json::json!(false));
        assert_eq!(
            details_clean["reason"],
            serde_json::json!("upstream_config_failed_rolled_back")
        );
    });
}

#[test]
fn f1_f2a_r2_p1_07_unborn_same_name_non_checkout_rejected_before_write() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx_seed = RemoteTrackingFixture::new("r2-p1-07-seed");
        let bare_url = fx_seed._bare_dir.path().to_string_lossy().into_owned();

        let unborn = TempGitRepo::new("turret-r2-p1-07-unborn", false);
        unborn.git_ok(&["remote", "add", "origin", &bare_url]);
        unborn.git_ok(&["fetch", "origin"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-r2-p1-07-data");
        let manager = unborn.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(unborn.path(), None)
            .await
            .expect("open unborn repo");
        assert_eq!(snap0.head_kind, HeadKind::Unborn);
        assert_eq!(snap0.head_branch.as_deref(), Some("main"));

        // 1) Unborn main + checkout_after_create=false + name="main" 在 track_upstream=true/false 双路径均写前拒绝
        for track_upstream in [true, false] {
            let err = branch_create(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "main".to_string(),
                    start_point: Some("refs/remotes/origin/main".to_string()),
                    checkout_after_create: false,
                    track_upstream,
                    operation_id: format!("op-r2-p1-07-block-{track_upstream}"),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                None,
            )
            .await
            .expect_err("unborn same-name non-checkout must be rejected before write");

            assert_eq!(err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                serde_json::json!("unborn_head_same_name_requires_checkout")
            );
            assert!(!local_branch_exists(&unborn, "main"));
            let refreshed = handle.refresh_snapshot(None).await.expect("refresh");
            assert_eq!(refreshed.head_kind, HeadKind::Unborn);
        }

        // 2) 更换分支名（不检出）允许创建且 HEAD 保持 Unborn
        let diff_name_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "main-copy".to_string(),
                start_point: Some("refs/remotes/origin/main".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p1-07-diff-name".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect("different branch name on unborn with checkout=false must succeed");
        assert_eq!(diff_name_res.snapshot.head_kind, HeadKind::Unborn);
        assert!(local_branch_exists(&unborn, "main-copy"));

        // 3) 勾选检出创建同名 main 允许且正常转为 Normal HEAD
        let co_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "main".to_string(),
                start_point: Some("refs/remotes/origin/main".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-r2-p1-07-co-same-name".to_string(),
                expected_state_version: diff_name_res.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("same branch name on unborn with checkout=true must succeed");
        assert_eq!(co_res.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(co_res.snapshot.head_branch.as_deref(), Some("main"));
        assert_eq!(
            probe_branch_upstream_full_ref(&unborn, "main").as_deref(),
            Some("refs/remotes/origin/main")
        );
    });
}

#[test]
fn f1_r2_p2_02_reader_list_refs_respects_effective_fetch_refspecs_for_overlapping_nested_head() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r2-p2-02");
        let bare_url = fx._bare_dir.path().to_string_lossy().into_owned();

        // origin 使用默认映射 +refs/heads/*:refs/remotes/origin/*
        // origin/feature 仅映射自己的 main
        fx.repo
            .git_ok(&["config", "--local", "remote.origin/feature.url", &bare_url]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "remote.origin/feature.fetch",
            "+refs/heads/main:refs/remotes/origin/feature/main",
        ]);
        fx.repo.git_ok(&[
            "update-ref",
            "refs/remotes/origin/feature/main",
            &fx.main_oid,
        ]);
        // 合法嵌套分支 refs/remotes/origin/feature/HEAD（非符号引用，实际唯一归属于 origin 的 feature/HEAD）
        fx.repo.git_ok(&[
            "update-ref",
            "refs/remotes/origin/feature/HEAD",
            &fx.remote_feature_oid,
        ]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-r2-p2-02-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R2-P2-02");

        let refs_snap = reader::list_refs_with_env(
            &handle,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &fx.repo.env_state,
        )
        .await
        .expect("list refs for R2-P2-02");

        // 顶层符号引用 origin/HEAD 仍被过滤
        assert!(
            !refs_snap
                .remote_branches
                .iter()
                .any(|e| e.full_name == "refs/remotes/origin/HEAD"),
            "symbolic origin/HEAD must remain hidden"
        );
        // refs/remotes/origin/feature/HEAD 必须按有效 refspec 归属 origin，而不是按最长前缀误归属 origin/feature
        let nested_head = refs_snap
            .remote_branches
            .iter()
            .find(|e| e.full_name == "refs/remotes/origin/feature/HEAD")
            .expect("nested feature/HEAD must be present in remote_branches");
        assert_eq!(
            nested_head.remote_name.as_deref(),
            Some("origin"),
            "refs/remotes/origin/feature/HEAD must belong to 'origin', not 'origin/feature'"
        );
        // refs/remotes/origin/feature/main 仍归属 origin/feature（两者重叠，按前缀回退）或明确展示
        assert!(refs_snap
            .remote_branches
            .iter()
            .any(|e| e.full_name == "refs/remotes/origin/feature/main"));

        // 写端基于 refs/remotes/origin/feature/HEAD 创建跟踪分支同样与读端完全一致
        let created = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/HEAD".to_string(),
                start_point: Some("refs/remotes/origin/feature/HEAD".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p2-02-track".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("creating tracking branch from overlapping nested HEAD must succeed");
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feature/HEAD.remote").as_deref(),
            Some("origin")
        );
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feature/HEAD.merge").as_deref(),
            Some("refs/heads/feature/HEAD")
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feature/HEAD").as_deref(),
            Some("refs/remotes/origin/feature/HEAD")
        );
        assert!(created.snapshot.state_version > snap0.state_version);
    });
}

#[test]
fn f1_r2_p2_05_linked_worktree_config_lock_resolves_common_dir_path() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r2-p2-05");
        let wt_guard = ExclusiveTempDir::new_or_panic("turret-r2-p2-05-wt");
        let wt_dir = wt_guard.path().join("linked-wt");
        let wt_dir_str = wt_dir.to_string_lossy().into_owned();
        fx.repo
            .git_ok(&["worktree", "add", "--detach", &wt_dir_str, "HEAD"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-r2-p2-05-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (wt_handle, snap0) = manager
            .open_repo_handle(&wt_dir, None)
            .await
            .expect("open linked worktree handle");

        assert_ne!(
            wt_handle.git_dir(),
            wt_handle.common_dir(),
            "linked worktree must have distinct git_dir and common_dir"
        );

        // 1) 直接验证相对路径 stderr 在 linked worktree 下解析为 common_dir/config.lock（而非 git_dir/config.lock）
        let common_lock_path = wt_handle.common_dir().join("config.lock");
        let git_dir_lock_path = wt_handle.git_dir().join("config.lock");
        let wt_cfg_lock_path = wt_handle.git_dir().join("config.worktree.lock");

        let parsed_common = detect_external_lock_from_stderr_with_common_dir(
            "error: could not lock config file .git/config: File exists",
            wt_handle.git_dir(),
            Some(wt_handle.common_dir()),
        )
        .expect("must detect config lock")
        .expect("must return lock path");
        assert_eq!(parsed_common, common_lock_path.to_string_lossy());
        assert_ne!(parsed_common, git_dir_lock_path.to_string_lossy());

        // 2) 未显式传入 common_dir 时，通过 git_dir/commondir 同样能解析出 common_dir/config.lock
        let parsed_via_commondir = detect_external_lock_from_stderr_with_common_dir(
            "error: could not lock config file .git/config: File exists",
            wt_handle.git_dir(),
            None,
        )
        .expect("must detect config lock via commondir")
        .expect("must return lock path");
        assert_eq!(
            fs::canonicalize(Path::new(&parsed_via_commondir).parent().expect("parent"))
                .unwrap_or_else(|_| PathBuf::from(&parsed_via_commondir)),
            fs::canonicalize(wt_handle.common_dir())
                .unwrap_or_else(|_| wt_handle.common_dir().to_path_buf())
        );

        // 3) 兼容 extensions.worktreeConfig：提及 config.worktree 时指向 git_dir/config.worktree.lock
        let parsed_wt_cfg = detect_external_lock_from_stderr_with_common_dir(
            "error: could not lock config file config.worktree: File exists",
            wt_handle.git_dir(),
            Some(wt_handle.common_dir()),
        )
        .expect("must detect worktree config lock")
        .expect("must return worktree config lock path");
        assert_eq!(parsed_wt_cfg, wt_cfg_lock_path.to_string_lossy());

        // 4) 真实 linked worktree 上放置 common_dir/config.lock，触发跟踪分支配置失败并精确识别锁路径
        fs::write(&common_lock_path, b"linked-wt-common-config-lock")
            .expect("write common_dir/config.lock");

        let err = branch_create(
            &wt_handle,
            BranchCreateRequest {
                repo_id: wt_handle.repo_id().to_string(),
                name: "feat/wt-config-lock".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r2-p2-05".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect_err("common_dir/config.lock must trigger ExternalLock in linked worktree");

        assert_eq!(err.code, AppErrorCode::ExternalLock);
        assert!(
            common_lock_path.exists(),
            "external config.lock must remain"
        );
        let details = err.details.as_ref().expect("details");
        let reported_lock = details["lockPath"]
            .as_str()
            .expect("ExternalLock details must carry lockPath");
        assert_eq!(
            Path::new(reported_lock).file_name(),
            Some(OsStr::new("config.lock"))
        );
        let reported_parent =
            fs::canonicalize(Path::new(reported_lock).parent().expect("lock parent"))
                .expect("canonicalize reported lock parent");
        let expected_common =
            fs::canonicalize(wt_handle.common_dir()).expect("canonicalize common_dir");
        let private_git_dir = fs::canonicalize(wt_handle.git_dir()).expect("canonicalize git_dir");
        assert_eq!(
            reported_parent, expected_common,
            "lockPath must resolve to shared common_dir/config.lock, not private git_dir"
        );
        assert_ne!(reported_parent, private_git_dir);

        fs::remove_file(&common_lock_path).expect("cleanup common_dir/config.lock");
    });
}
