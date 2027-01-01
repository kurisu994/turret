//! F1：从远端引用直接创建本地跟踪分支的真实隔离 Git 集成测试（核心路径、双克隆对照、简写歧义与嵌套 HEAD）。
//! 严守隔离红线：每例使用独立临时 bare 仓与本地工作仓、受控 Git 环境与隔离应用数据目录，
//! 零平台 `#[cfg]` 分支，且使用运行时 Builder 而非 Tokio 宏。

use super::*;

/// 搭建带隔离 bare 远端 `origin`（含 `main`、`feature/login`、`origin/HEAD` 符号引用与标签 `v1.0.0`）的测试仓库
pub(super) struct RemoteTrackingFixture {
    pub(super) _bare_dir: ExclusiveTempDir,
    pub(super) repo: TempGitRepo,
    pub(super) main_oid: String,
    pub(super) remote_feature_oid: String,
}

impl RemoteTrackingFixture {
    pub(super) fn new(label: &str) -> Self {
        let bare_dir = ExclusiveTempDir::new_or_panic(&format!("turret-f1-bare-{label}"));
        let repo = TempGitRepo::new(&format!("turret-f1-work-{label}"), true);

        let isolated_envs = repo.isolated_git_envs();
        let init_bare = build_isolated_test_git_cmd(
            &repo.env_state,
            bare_dir.path(),
            &["init", "--bare"],
            &isolated_envs,
        )
        .output()
        .expect("run git init --bare");
        assert!(
            init_bare.status.success(),
            "git init --bare failed: {}",
            String::from_utf8_lossy(&init_bare.stderr)
        );

        let bare_url = bare_dir.path().to_string_lossy().into_owned();
        repo.git_ok(&["remote", "add", "origin", &bare_url]);
        let main_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.git_ok(&["tag", "v1.0.0"]);
        repo.git_ok(&["push", "-u", "origin", "main"]);

        // 在远端创建 feature/login 分支并带独立提交，随后删除本地分支仅保留 refs/remotes/origin/feature/login
        repo.git_ok(&["checkout", "-b", "feature/login"]);
        repo.write_file("login.txt", b"remote login implementation\n");
        repo.git_ok(&["add", "login.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add remote login branch"]);
        let remote_feature_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.git_ok(&["push", "origin", "feature/login"]);

        repo.git_ok(&["checkout", "main"]);
        repo.git_ok(&["branch", "-D", "feature/login"]);
        repo.git_ok(&["fetch", "origin"]);
        repo.git_ok(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ]);

        Self {
            _bare_dir: bare_dir,
            repo,
            main_oid,
            remote_feature_oid,
        }
    }
}

/// 严格只读检查本地分支 `refs/heads/<short>` 是否存在：
/// 仅退出码 0 判存在、退出码 1 且 stderr 为空判不存在，任何其他 Git 命令异常直接 panic 防假绿（P2-07）。
pub(super) fn local_branch_exists(repo: &TempGitRepo, short_name: &str) -> bool {
    let full_ref = format!("refs/heads/{short_name}");
    let isolated_envs = repo.isolated_git_envs();
    let out = build_isolated_test_git_cmd(
        &repo.env_state,
        repo.path(),
        &["show-ref", "--verify", "--quiet", "--", &full_ref],
        &isolated_envs,
    )
    .output()
    .expect("run git show-ref --verify");
    if out.status.success() {
        return true;
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(1) && stderr.trim().is_empty() {
        return false;
    }
    panic!(
        "unexpected git show-ref error for '{full_ref}': status={:?}, stderr={stderr}",
        out.status.code()
    );
}

/// 严格只读查询本地配置键 `branch.<short>.<key>`（仅退出码 1 判不存在，其他错误直接 panic，P2-07）
pub(super) fn probe_local_config_optional(repo: &TempGitRepo, key: &str) -> Option<String> {
    let isolated_envs = repo.isolated_git_envs();
    let out = build_isolated_test_git_cmd(
        &repo.env_state,
        repo.path(),
        &["config", "--local", "--get", "--", key],
        &isolated_envs,
    )
    .output()
    .expect("run git config --local --get");
    if out.status.success() {
        return Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(1) && stderr.trim().is_empty() {
        return None;
    }
    panic!(
        "unexpected git config --local --get error for '{key}': status={:?}, stderr={stderr}",
        out.status.code()
    );
}

/// 严格只读查询指定本地分支的上游完整引用名（`refs/remotes/...`）：
/// 使用 `for-each-ref` + `config --local --get` 双重校验，绝不把任意非零退出码误当“无上游”（P2-07）。
pub(super) fn probe_branch_upstream_full_ref(
    repo: &TempGitRepo,
    branch_short: &str,
) -> Option<String> {
    assert!(
        local_branch_exists(repo, branch_short),
        "probe_branch_upstream_full_ref requires existing local branch '{branch_short}'"
    );
    let full_ref = format!("refs/heads/{branch_short}");
    let isolated_envs = repo.isolated_git_envs();
    let out = build_isolated_test_git_cmd(
        &repo.env_state,
        repo.path(),
        &["for-each-ref", "--format=%(upstream)", "--", &full_ref],
        &isolated_envs,
    )
    .output()
    .expect("run git for-each-ref --format=%(upstream)");
    assert!(
        out.status.success(),
        "git for-each-ref failed for '{full_ref}': status={:?}, stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() {
        // 进一步确认 rev-parse @{u} 明确报“no upstream”而非其他异常
        let rev_expr = format!("{branch_short}@{{u}}");
        let check = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["rev-parse", "--abbrev-ref", &rev_expr],
            &isolated_envs,
        )
        .output()
        .expect("run git rev-parse --abbrev-ref @{u}");
        let stderr_lower = String::from_utf8_lossy(&check.stderr).to_ascii_lowercase();
        assert!(
            check.status.code() == Some(128) && stderr_lower.contains("no upstream"),
            "expected explicit 'no upstream' diagnostic for '{branch_short}', got status={:?}, stderr={}",
            check.status.code(),
            String::from_utf8_lossy(&check.stderr)
        );
        None
    } else {
        Some(val)
    }
}

/// 严格只读读取当前仓库全部本地分支名列表（用于前后真值核对）
pub(super) fn list_local_branches_sorted(repo: &TempGitRepo) -> Vec<String> {
    let isolated_envs = repo.isolated_git_envs();
    let out = build_isolated_test_git_cmd(
        &repo.env_state,
        repo.path(),
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        &isolated_envs,
    )
    .output()
    .expect("run git for-each-ref refs/heads");
    assert!(
        out.status.success(),
        "git for-each-ref refs/heads failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    names.sort();
    names
}

#[test]
fn f1_track_upstream_create_and_checkout_sets_upstream_and_switches_head() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("co");
        // 即便仓库关闭了 autoSetupMerge，显式 track_upstream=true 仍必须建立上游跟踪
        fx.repo
            .git_ok(&["config", "--local", "branch.autoSetupMerge", "false"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-co-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for F1 track+checkout test");

        // 1. 使用规范远端引用 refs/remotes/origin/feature/login 创建并检出同名本地跟踪分支
        let res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/login".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-f1-track-co".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("branch_create with track_upstream=true and checkout=true must succeed");

        assert_eq!(res.snapshot.state_version, res.refs.state_version);
        assert_eq!(res.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(res.snapshot.head_branch.as_deref(), Some("feature/login"));
        assert_eq!(
            res.snapshot.head_oid.as_deref(),
            Some(fx.remote_feature_oid.as_str())
        );
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/feature/login"
        );
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["rev-parse", "HEAD"]).trim(),
            fx.remote_feature_oid
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feature/login").as_deref(),
            Some("refs/remotes/origin/feature/login")
        );
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feature/login.remote").as_deref(),
            Some("origin")
        );
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feature/login.merge").as_deref(),
            Some("refs/heads/feature/login")
        );
        let created_entry = res
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "feature/login")
            .expect("created tracking branch must appear in refs.local_branches");
        assert!(created_entry.is_head);
        assert_eq!(
            created_entry.upstream_full_name.as_deref(),
            Some("refs/remotes/origin/feature/login")
        );

        // 2. 自定义本地分支名 + 无歧义远端短名 origin/feature/login 也应正确建立上游跟踪
        let custom_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "local/login-review".to_string(),
                start_point: Some("origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-f1-track-custom-name".to_string(),
                expected_state_version: res.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("custom local name tracking remote branch must succeed");
        assert_eq!(
            custom_res.snapshot.head_branch.as_deref(),
            Some("local/login-review")
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "local/login-review").as_deref(),
            Some("refs/remotes/origin/feature/login")
        );
    });
}

#[test]
fn f1_track_upstream_create_without_checkout_preserves_head_and_sets_upstream() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("stay");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-stay-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for F1 track+stay test");

        let res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/login-stay".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-f1-track-stay".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("branch_create with track_upstream=true and checkout=false must succeed");

        assert_eq!(res.snapshot.state_version, res.refs.state_version);
        assert_eq!(res.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(res.snapshot.head_branch.as_deref(), Some("main"));
        assert_eq!(res.snapshot.head_oid.as_deref(), Some(fx.main_oid.as_str()));
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/main"
        );
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["rev-parse", "HEAD"]).trim(),
            fx.main_oid
        );

        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feature/login-stay").as_deref(),
            Some("refs/remotes/origin/feature/login")
        );
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["rev-parse", "refs/heads/feature/login-stay"])
                .trim(),
            fx.remote_feature_oid
        );
        let entry = res
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "feature/login-stay")
            .expect("created branch must exist in refs snapshot");
        assert!(!entry.is_head);
        assert_eq!(
            entry.upstream_full_name.as_deref(),
            Some("refs/remotes/origin/feature/login")
        );
    });
}

#[test]
fn f1_track_upstream_rejects_invalid_non_remote_ambiguous_and_symref_start_points() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("reject");
        fx.repo
            .git_ok(&["update-ref", "refs/remotes/origin/ambig", &fx.main_oid]);
        fx.repo
            .git_ok(&["update-ref", "refs/heads/origin/ambig", &fx.main_oid]);
        fx.repo
            .git_ok(&["update-ref", "refs/remotes/ghost/branch", &fx.main_oid]);

        let before_branches = list_local_branches_sorted(&fx.repo);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-reject-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, _snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for F1 invalid start_point test");

        let invalid_cases: Vec<(&str, Option<String>)> = vec![
            ("none", None),
            ("empty", Some(String::new())),
            ("whitespace", Some("   ".to_string())),
            ("bare-oid", Some(fx.remote_feature_oid.clone())),
            ("local-full-ref", Some("refs/heads/main".to_string())),
            ("local-short-name", Some("main".to_string())),
            ("tag-full-ref", Some("refs/tags/v1.0.0".to_string())),
            (
                "missing-remote-ref",
                Some("refs/remotes/origin/does-not-exist".to_string()),
            ),
            ("option-injection-long", Some("--track=direct".to_string())),
            ("option-injection-short", Some("-b".to_string())),
            (
                "remote-head-symref-full",
                Some("refs/remotes/origin/HEAD".to_string()),
            ),
            ("remote-head-symref-short", Some("origin/HEAD".to_string())),
            ("ambiguous-short-name", Some("origin/ambig".to_string())),
            (
                "unconfigured-remote",
                Some("refs/remotes/ghost/branch".to_string()),
            ),
        ];

        for (idx, (case_label, bad_start_point)) in invalid_cases.into_iter().enumerate() {
            let candidate_name = format!("rejected/case-{idx}-{case_label}");
            let cur_ver = handle.latest_snapshot().state_version;
            let err = branch_create(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: candidate_name.clone(),
                    start_point: bad_start_point,
                    checkout_after_create: idx % 2 == 0,
                    track_upstream: true,
                    operation_id: format!("op-f1-reject-{idx}"),
                    expected_state_version: cur_ver,
                },
                None,
            )
            .await
            .expect_err(&format!(
                "invalid track_upstream start_point case '{case_label}' must be rejected"
            ));
            assert_eq!(
                err.code,
                AppErrorCode::InvalidInput,
                "case '{case_label}' must return InvalidInput, got: {err:?}"
            );
            assert!(
                !local_branch_exists(&fx.repo, &candidate_name),
                "rejected case '{case_label}' must not create local branch '{candidate_name}'"
            );
            assert_eq!(
                git_readonly_probe_stdout(&fx.repo, &["symbolic-ref", "HEAD"]).trim(),
                "refs/heads/main"
            );
            assert_eq!(
                git_readonly_probe_stdout(&fx.repo, &["rev-parse", "HEAD"]).trim(),
                fx.main_oid
            );
        }

        // 非 HEAD 名的远端符号引用（refs/remotes/origin/alias -> refs/remotes/origin/main）必须拒绝，且写后重读真实 HEAD/OID 验证零变更（P2-07）
        fx.repo.git_ok(&[
            "symbolic-ref",
            "refs/remotes/origin/alias",
            "refs/remotes/origin/main",
        ]);
        let sym_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "rejected/symref-alias".to_string(),
                start_point: Some("refs/remotes/origin/alias".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-f1-reject-symref-alias".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("non-HEAD remote symbolic ref must be rejected");
        assert_eq!(sym_err.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "rejected/symref-alias"));
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/main"
        );
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["rev-parse", "HEAD"]).trim(),
            fx.main_oid
        );
        assert_eq!(list_local_branches_sorted(&fx.repo), before_branches);
    });
}

#[test]
fn f1_shorthand_ambiguity_covers_all_gitrevisions_candidates_and_nested_head_branch() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("p2-02-03");
        let bare_url = fx._bare_dir.path().to_string_lossy().into_owned();

        // P2-02 场景 1：远端名为 `heads`，本地存在 `refs/heads/main`，远端存在 `refs/remotes/heads/main`
        // 按 gitrevisions，`heads/main` 会命中 `refs/<raw> == refs/heads/main` 产生歧义 -> 简写必须拒绝，规范全名放行
        fx.repo.git_ok(&["remote", "add", "heads", &bare_url]);
        fx.repo.git_ok(&["fetch", "heads"]);

        // P2-02 场景 1b：远端名为 `tags`，存在标签 `refs/tags/v1.0.0` 与远端 `refs/remotes/tags/v1.0.0` -> 简写 `tags/v1.0.0` 拒绝
        fx.repo.git_ok(&["remote", "add", "tags", &bare_url]);
        fx.repo
            .git_ok(&["update-ref", "refs/remotes/tags/v1.0.0", &fx.main_oid]);

        // P2-02 场景 2：存在远端 `team/sub` 及其默认符号引用 `refs/remotes/team/sub/HEAD`
        // 简写 `team/sub` 会命中 gitrevisions 候选 `refs/remotes/<raw>/HEAD` -> 必须拒绝并提示歧义
        fx.repo.git_ok(&["remote", "add", "team/sub", &bare_url]);
        fx.repo.git_ok(&["fetch", "team/sub"]);
        fx.repo.git_ok(&[
            "symbolic-ref",
            "refs/remotes/team/sub/HEAD",
            "refs/remotes/team/sub/main",
        ]);

        // P2-03：远端真实分支 `feature/HEAD`（直接提交引用，非符号引用）必须允许跟踪；顶层 `team/sub/HEAD` 拒绝
        fx.repo.git_ok(&["checkout", "-b", "feature/HEAD"]);
        fx.repo
            .write_file("nested_head.txt", b"nested head branch\n");
        fx.repo.git_ok(&["add", "nested_head.txt"]);
        fx.repo
            .git_ok(&["commit", "-m", "feat: add nested feature/HEAD"]);
        let nested_head_oid = git_readonly_probe_stdout(&fx.repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        fx.repo.git_ok(&["push", "origin", "feature/HEAD"]);
        fx.repo.git_ok(&["checkout", "main"]);
        fx.repo.git_ok(&["branch", "-D", "feature/HEAD"]);
        fx.repo.git_ok(&["fetch", "origin"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-p2-02-03-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for P2-02 / P2-03 test");

        // 1) `heads/main` 简写与 `refs/heads/main`（即 `refs/<raw>`）冲突 -> 拒绝
        let heads_shorthand_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "rejected/heads-shorthand".to_string(),
                start_point: Some("heads/main".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p2-02-heads-shorthand".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect_err("shorthand 'heads/main' conflicts with refs/heads/main and must be rejected");
        assert_eq!(heads_shorthand_err.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "rejected/heads-shorthand"));

        // 2) 使用完整引用 `refs/remotes/heads/main` 则无歧义 -> 成功
        let heads_full_ok = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "ok/from-heads-remote".to_string(),
                start_point: Some("refs/remotes/heads/main".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p2-02-heads-full".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect("full ref 'refs/remotes/heads/main' must succeed");
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "ok/from-heads-remote").as_deref(),
            Some("refs/remotes/heads/main")
        );
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.ok/from-heads-remote.remote").as_deref(),
            Some("heads")
        );

        // 3) 简写 `tags/v1.0.0` 与 `refs/tags/v1.0.0` 冲突，简写 `team/sub` 与 `refs/remotes/team/sub/HEAD` 冲突 -> 均拒绝
        let tags_shorthand_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "rejected/tags-shorthand".to_string(),
                start_point: Some("tags/v1.0.0".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p2-02-tags-shorthand".to_string(),
                expected_state_version: heads_full_ok.snapshot.state_version,
            },
            None,
        )
        .await
        .expect_err("shorthand 'tags/v1.0.0' conflicts with refs/tags/v1.0.0");
        assert_eq!(tags_shorthand_err.code, AppErrorCode::InvalidInput);
        assert!(tags_shorthand_err.message.contains("refs/tags/v1.0.0"));
        assert!(!local_branch_exists(&fx.repo, "rejected/tags-shorthand"));

        let team_sub_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "rejected/team-sub-shorthand".to_string(),
                start_point: Some("team/sub".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p2-02-team-sub".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("shorthand 'team/sub' conflicts with refs/remotes/team/sub/HEAD");
        assert_eq!(team_sub_err.code, AppErrorCode::InvalidInput);
        assert!(team_sub_err.message.contains("refs/remotes/team/sub/HEAD"));
        assert!(!local_branch_exists(
            &fx.repo,
            "rejected/team-sub-shorthand"
        ));

        // 3b) 含斜杠远端 `team/sub` 下的顶层 `refs/remotes/team/sub/HEAD` 仍必须被拒绝（P2-03 负向）
        let slash_remote_head_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "rejected/team-sub-head".to_string(),
                start_point: Some("refs/remotes/team/sub/HEAD".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p2-03-slash-remote-head".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("top-level HEAD of slash remote 'refs/remotes/team/sub/HEAD' must be rejected");
        assert_eq!(slash_remote_head_err.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "rejected/team-sub-head"));

        // 4) P2-03 正向：合法嵌套分支 `refs/remotes/origin/feature/HEAD` 与简写 `origin/feature/HEAD` 均成功建立跟踪
        let nested_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/HEAD".to_string(),
                start_point: Some("refs/remotes/origin/feature/HEAD".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-p2-03-nested-head-full".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect("nested remote branch 'refs/remotes/origin/feature/HEAD' must succeed");
        assert_eq!(
            nested_res.snapshot.head_branch.as_deref(),
            Some("feature/HEAD")
        );
        assert_eq!(
            nested_res.snapshot.head_oid.as_deref(),
            Some(nested_head_oid.as_str())
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feature/HEAD").as_deref(),
            Some("refs/remotes/origin/feature/HEAD")
        );
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feature/HEAD.merge").as_deref(),
            Some("refs/heads/feature/HEAD")
        );

        let nested_short_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "local/nested-head-copy".to_string(),
                start_point: Some("origin/feature/HEAD".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p2-03-nested-head-short".to_string(),
                expected_state_version: nested_res.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("shorthand 'origin/feature/HEAD' must succeed");
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "local/nested-head-copy").as_deref(),
            Some("refs/remotes/origin/feature/HEAD")
        );
        assert_eq!(
            nested_short_res.snapshot.head_branch.as_deref(),
            Some("feature/HEAD")
        );
    });
}

#[test]
fn f1_dual_clone_workflow_tracks_remote_branch_and_reflects_upstream_updates() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 独立 bare + Clone A（发布者）+ Clone B（消费者）双克隆对照（P2-07）
        let bare_dir = ExclusiveTempDir::new_or_panic("turret-f1-dual-bare");
        let clone_a = TempGitRepo::new("turret-f1-dual-clone-a", true);
        let clone_b = TempGitRepo::new("turret-f1-dual-clone-b", false);

        let init_bare = build_isolated_test_git_cmd(
            &clone_a.env_state,
            bare_dir.path(),
            &["init", "--bare"],
            &clone_a.isolated_git_envs(),
        )
        .output()
        .expect("init bare for dual clone");
        assert!(init_bare.status.success());

        let bare_url = bare_dir.path().to_string_lossy().into_owned();
        clone_a.git_ok(&["remote", "add", "origin", &bare_url]);
        clone_a.git_ok(&["push", "-u", "origin", "main"]);
        clone_a.git_ok(&["checkout", "-b", "feature/dual-sync"]);
        clone_a.write_file("dual.txt", b"v1 from clone A\n");
        clone_a.git_ok(&["add", "dual.txt"]);
        clone_a.git_ok(&["commit", "-m", "feat: dual v1"]);
        let v1_oid = git_readonly_probe_stdout(&clone_a, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        clone_a.git_ok(&["push", "-u", "origin", "feature/dual-sync"]);

        // Clone B 同步 main 与 feature/dual-sync，初始检出 main
        clone_b.git_ok(&["remote", "add", "origin", &bare_url]);
        clone_b.git_ok(&["fetch", "origin"]);
        clone_b.git_ok(&["checkout", "-b", "main", "refs/remotes/origin/main"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-dual-data");
        let manager = clone_b.new_isolated_manager(data_dir.path());
        let (handle_b, snap_b0) = manager
            .open_repo_handle(clone_b.path(), None)
            .await
            .expect("open clone B");

        let created = branch_create(
            &handle_b,
            BranchCreateRequest {
                repo_id: handle_b.repo_id().to_string(),
                name: "feature/dual-sync".to_string(),
                start_point: Some("refs/remotes/origin/feature/dual-sync".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-f1-dual-track".to_string(),
                expected_state_version: snap_b0.state_version,
            },
            None,
        )
        .await
        .expect("clone B tracking branch create must succeed");
        assert_eq!(created.snapshot.head_oid.as_deref(), Some(v1_oid.as_str()));
        assert_eq!(clone_b.read_file("dual.txt"), b"v1 from clone A\n");
        assert_eq!(
            probe_branch_upstream_full_ref(&clone_b, "feature/dual-sync").as_deref(),
            Some("refs/remotes/origin/feature/dual-sync")
        );

        // Clone A 再推 v2，Clone B fetch 后读取 refs 必须准确显示落后上游 1 个提交
        clone_a.write_file("dual.txt", b"v2 from clone A\n");
        clone_a.git_ok(&["add", "dual.txt"]);
        clone_a.git_ok(&["commit", "-m", "feat: dual v2"]);
        clone_a.git_ok(&["push", "origin", "feature/dual-sync"]);

        clone_b.git_ok(&["fetch", "origin"]);
        let _ = handle_b
            .refresh_snapshot(None)
            .await
            .expect("refresh clone B after fetch");
        let refs_after = reader::list_refs_with_env(
            &handle_b,
            ListRefsRequest {
                repo_id: handle_b.repo_id().to_string(),
            },
            handle_b.env_state(),
        )
        .await
        .expect("list refs after dual clone update");
        let tracked = refs_after
            .local_branches
            .iter()
            .find(|b| b.short_name == "feature/dual-sync")
            .expect("tracked branch present");
        assert_eq!(
            tracked.upstream_full_name.as_deref(),
            Some("refs/remotes/origin/feature/dual-sync")
        );
        let ab = tracked
            .ahead_behind
            .expect("ahead_behind populated for tracked branch");
        assert_eq!(ab.ahead, 0);
        assert_eq!(ab.behind, 1);
    });
}

#[test]
fn f1_track_upstream_false_and_omitted_preserve_legacy_behavior() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("legacy");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-legacy-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for F1 legacy compatibility test");

        // 1. track_upstream = false 且起点为远端分支：沿用原行为（冻结提交 OID 创建分支，不建立上游跟踪）
        let no_track_from_remote = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/untracked-from-remote".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: false,
                operation_id: "op-f1-legacy-remote".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("track_upstream=false from remote ref must preserve original behavior");
        assert_eq!(
            no_track_from_remote.snapshot.head_branch.as_deref(),
            Some("feat/untracked-from-remote")
        );
        assert_eq!(
            no_track_from_remote.snapshot.head_oid.as_deref(),
            Some(fx.remote_feature_oid.as_str())
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feat/untracked-from-remote"),
            None,
            "track_upstream=false must NOT set upstream tracking"
        );
        let untracked_entry = no_track_from_remote
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "feat/untracked-from-remote")
            .expect("created branch must appear in refs");
        assert_eq!(untracked_entry.upstream_full_name, None);

        // 2. 省略 trackUpstream 的旧版 JSON 反序列化默认 false 并从 HEAD 创建分支
        let legacy_req: BranchCreateRequest = serde_json::from_value(serde_json::json!({
            "repoId": handle.repo_id(),
            "name": "feat/default-omitted",
            "startPoint": null,
            "checkoutAfterCreate": false,
            "operationId": "op-f1-legacy-default",
            "expectedStateVersion": no_track_from_remote.snapshot.state_version
        }))
        .expect("deserialize legacy JSON without trackUpstream");
        assert!(!legacy_req.track_upstream);

        let omitted_res = branch_create(&handle, legacy_req, None)
            .await
            .expect("omitted trackUpstream must behave identically to false");
        assert_eq!(
            omitted_res.snapshot.head_branch.as_deref(),
            Some("feat/untracked-from-remote")
        );
        assert!(local_branch_exists(&fx.repo, "feat/default-omitted"));
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feat/default-omitted"),
            None
        );
    });
}

#[test]
fn f1_direct_checkout_ref_on_remote_branch_still_enters_detached_head() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("detached");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-detached-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for F1 direct checkout_ref detached test");

        let co_res = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/remotes/origin/feature/login".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-f1-direct-checkout-remote".to_string(),
                expected_state_version: snap0.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("direct checkout_ref on remote ref must succeed");

        assert_eq!(co_res.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(co_res.snapshot.head_branch, None);
        assert_eq!(
            co_res.snapshot.head_oid.as_deref(),
            Some(fx.remote_feature_oid.as_str())
        );
        assert!(!local_branch_exists(&fx.repo, "feature/login"));
    });
}

#[test]
fn f1_track_upstream_respects_external_lock_and_dirty_worktree_guards() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("guards");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-guards-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for F1 guard test");

        // 1. 存在外部 index.lock 时拒绝执行且绝不删除外部锁
        let lock_path = handle.git_dir().join("index.lock");
        std::fs::write(&lock_path, b"external-lock-sentinel").expect("write external index.lock");
        let lock_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/blocked-by-lock".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-f1-guard-lock".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect_err("external index.lock must block tracking branch creation");
        assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
        assert!(
            lock_path.exists(),
            "external index.lock must never be deleted"
        );
        assert!(!local_branch_exists(&fx.repo, "feature/blocked-by-lock"));
        std::fs::remove_file(&lock_path).expect("cleanup external index.lock");

        // 2. 工作区存在会被检出覆盖的未跟踪文件 login.txt 时，拒绝覆盖并完整保留原文件内容、不建分支
        let dirty_bytes = b"precious local untracked login work\n";
        fx.repo.write_file("login.txt", dirty_bytes);
        let dirty_snap = handle.refresh_snapshot(None).await.expect("refresh dirty");
        let dirty_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/blocked-by-dirty".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-f1-guard-dirty".to_string(),
                expected_state_version: dirty_snap.state_version,
            },
            None,
        )
        .await
        .expect_err("dirty worktree collision must block tracking branch checkout");
        assert_eq!(dirty_err.code, AppErrorCode::RepoConflict);
        assert!(!local_branch_exists(&fx.repo, "feature/blocked-by-dirty"));
        assert_eq!(
            std::fs::read(fx.repo.path().join("login.txt")).expect("read preserved dirty file"),
            dirty_bytes
        );

        // 3. 脏工作区下不检出建跟踪分支（checkout_after_create=false）应成功且原脏文件一字不改
        let stay_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/dirty-stay-ok".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-f1-dirty-stay".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect("non-checkout tracking branch create must succeed on dirty worktree");
        assert_eq!(stay_res.snapshot.head_branch.as_deref(), Some("main"));
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feature/dirty-stay-ok").as_deref(),
            Some("refs/remotes/origin/feature/login")
        );
        assert_eq!(
            std::fs::read(fx.repo.path().join("login.txt")).expect("read preserved dirty file"),
            dirty_bytes
        );
    });
}
