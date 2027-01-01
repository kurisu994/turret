//! M1.2 Wave 4A 第 5 轮（1 P0 + 6 P1 清零）精准回归测试套件：
//! - `W4A-R4-P0-01`：`reftable` 仓库远端标签删除/推送遇到指向本地标签或其他远端映射的符号追踪引用（单跳与多跳）时安全拦截且本地标签完好；
//! - `W4A-R4-P1-01`：`reftable` 仓库正常标签推送（单推/全推）与本地删除不再误判 `StaleState`，且对符号引用标签严格保留禁止解引用语义；
//! - `W4A-R2-P1-02`：精确与通配 refspec 规范化严格对齐 Git 语义（`refs/tags/v1:v1 -> refs/heads/v1`、`refs/heads/main:notes/test -> refs/heads/notes/test`、`+*:*` 覆盖完整 `refs/*` 拦截跨远端冲突）；
//! - `W4A-R1-P1-04`：Git 2.46+ 外部 `include` 空 `pushurl=` 在前 + 尾段两条重复 `pushurl=A` 写前拒绝（零修改），以及存在 `insteadOf`/`pushInsteadOf` 与继承态时的写后完整有效序列核验；
//! - `W4A-R1-P1-06`：含非 UTF-8 原始字节 URL 拒绝整体重建，原位编辑无损保真未选中项原始字节，且原始字节被篡改为 UTF-8 替换字符时回滚核验精准检出并拒绝谎报成功；
//! - `W4A-R4-P1-02`：嵌套补偿外层恢复成功时彻底清理内层残留错误字段与失败文案（绝不出现 `rollbackSucceeded=true` 与 `rollbackError` / 中间态 `actualRemoteState` / 失败文案并存）。

use super::*;
use crate::git::cli_writer::branch_remote_refspec::{
    extract_normalized_positive_fetch_dst, refspec_dst_may_intersect_namespace,
    refspec_dst_pattern_matches_ref, NormalizedFetchDst,
};

/// 读取 `git remote get-url --all [--push]` 的原始字节行序列（只读探针，无损保留非 UTF-8 原始字节）
fn read_effective_remote_url_bytes(
    fx: &DualBareRemotesFixture,
    repo_dir: &Path,
    remote: &str,
    push: bool,
) -> Vec<Vec<u8>> {
    let mut args = vec!["--no-optional-locks", "remote", "get-url", "--all"];
    if push {
        args.push("--push");
    }
    args.push("--");
    args.push(remote);
    let mut envs = fx.isolated_git_envs();
    envs.push((OsString::from("GIT_OPTIONAL_LOCKS"), OsString::from("0")));
    let out = build_isolated_test_git_cmd(&fx.env_state, repo_dir, &args, &envs)
        .output()
        .expect("run git remote get-url --all");
    assert!(
        out.status.success(),
        "git remote get-url failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .filter(|l| !l.is_empty())
        .map(|l| l.to_vec())
        .collect()
}

/// 在独立临时目录创建真实 `reftable` 引用后端工作仓库（要求 Git >= 2.45）
fn create_reftable_work_repo(fx: &DualBareRemotesFixture, dir_name: &str) -> PathBuf {
    let repo = fx.root.path().join(dir_name);
    fs::create_dir_all(&repo).expect("create reftable repo dir");
    fx.git_ok_in(
        &repo,
        &["init", "--template=", "--ref-format=reftable", "-b", "main"],
    );
    fx.configure_repo(&repo);
    assert!(
        repo.join(".git").join("reftable").is_dir(),
        "expected genuine reftable backend directory at '{}'",
        repo.display()
    );
    assert_eq!(
        fx.git_readonly_stdout_in(&repo, &["rev-parse", "--show-ref-format"]),
        "reftable"
    );
    fs::write(repo.join("README.md"), b"reftable base\n").expect("write README.md");
    fx.git_ok_in(&repo, &["add", "README.md"]);
    fx.git_ok_in(&repo, &["commit", "-m", "feat: reftable commit A"]);
    fs::write(repo.join("app.txt"), b"reftable v2\n").expect("write app.txt");
    fx.git_ok_in(&repo, &["add", "app.txt"]);
    fx.git_ok_in(&repo, &["commit", "-m", "feat: reftable commit B"]);
    repo
}

/// W4A-R4-P0-01：真实 `reftable` 仓库远端标签删除与推送遇到指向本地保护标签（单跳与多跳）
/// 或中间跳侵入另一远端命名空间的 `reftable` 符号追踪引用时，必须安全拦截且本地保护标签与远端标签完好无损。
#[test]
fn r5_p0_01_reftable_remote_tag_delete_blocks_tracking_symref_to_local_tag() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r5-p0-01-reftable");
    let reftable_repo = create_reftable_work_repo(&fx, "reftable-p0");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&reftable_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&reftable_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&reftable_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&reftable_repo, &["remote", "add", "backup", &bare_b_url]);
    fx.git_ok_in(
        &reftable_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.origin.fetch",
            "+refs/tags/*:refs/remotes/origin/tags/*",
        ],
    );
    fx.git_ok_in(&reftable_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&reftable_repo, &["tag", "v1", &commit_b]);
    fx.git_ok_in(&reftable_repo, &["tag", "v2", &commit_b]);
    fx.git_ok_in(&reftable_repo, &["tag", "v3", &commit_b]);
    fx.git_ok_in(&reftable_repo, &["tag", "keep", &commit_a]);
    fx.git_ok_in(
        &reftable_repo,
        &["push", "origin", "refs/tags/v1", "refs/tags/v2", "refs/tags/v3"],
    );

    // 1) 单跳 reftable 符号引用直接指向本地标签 keep：refs/remotes/origin/tags/v1 -> refs/tags/keep
    fx.git_ok_in(
        &reftable_repo,
        &["symbolic-ref", "refs/remotes/origin/tags/v1", "refs/tags/keep"],
    );
    // 2) 两跳 reftable 符号引用链最终指向本地标签 keep：v2 -> mid -> refs/tags/keep
    fx.git_ok_in(
        &reftable_repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/tags/mid",
            "refs/tags/keep",
        ],
    );
    fx.git_ok_in(
        &reftable_repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/tags/v2",
            "refs/remotes/origin/tags/mid",
        ],
    );
    // 3) 中间跳经过另一远端命名空间后回到 origin：v3 -> backup/bridge -> origin/tags/safe
    fx.git_ok_in(
        &reftable_repo,
        &["update-ref", "refs/remotes/origin/tags/safe", &commit_b],
    );
    fx.git_ok_in(
        &reftable_repo,
        &[
            "symbolic-ref",
            "refs/remotes/backup/bridge",
            "refs/remotes/origin/tags/safe",
        ],
    );
    fx.git_ok_in(
        &reftable_repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/tags/v3",
            "refs/remotes/backup/bridge",
        ],
    );

    // 确证没有松散文件（纯 reftable 存储）
    assert!(
        !reftable_repo
            .join(".git")
            .join("refs")
            .join("remotes")
            .join("origin")
            .join("tags")
            .join("v1")
            .exists(),
        "reftable symref must not exist as loose file"
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&reftable_repo)
            .await
            .expect("open reftable_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 删除远端标签 v1（单跳指向本地 refs/tags/keep）-> 必须拦截且本地 keep 与远端 v1 均完好
        let err_del_v1 = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v1".to_string(),
                expected_remote_object_oid: commit_b.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p0-01-del-v1".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("reftable tracking symref -> local refs/tags/keep MUST block remote tag delete");
        assert_eq!(err_del_v1.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_del_v1
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("unsafe_remote_tag_tracking_symref")
        );

        // 2. 删除远端标签 v2（两跳链 -> refs/tags/keep）-> 同样必须拦截
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap1");
        let err_del_v2 = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v2".to_string(),
                expected_remote_object_oid: commit_b.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p0-01-del-v2".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("two-hop reftable symref chain -> local tag MUST block remote tag delete");
        assert_eq!(err_del_v2.code, AppErrorCode::InvalidInput);

        // 3. 删除远端标签 v3（中间跳落入 backup 远端命名空间后又跳回 origin）-> --no-recurse 逐跳必须精准拦截
        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap2");
        let err_del_v3 = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v3".to_string(),
                expected_remote_object_oid: commit_b.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p0-01-del-v3".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("intermediate hop through another remote namespace MUST be blocked by --no-recurse");
        assert_eq!(err_del_v3.code, AppErrorCode::InvalidInput);

        // 4. 推送标签 v1 同样必须安全拦截
        let snap3 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap3");
        let err_push_v1 = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v1".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v1".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p0-01-push-v1".to_string(),
                expected_state_version: snap3.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("reftable tracking symref -> local tag MUST block tag push");
        assert_eq!(err_push_v1.code, AppErrorCode::InvalidInput);

        // 终验：本地保护标签 keep 与远端 v1/v2/v3 均完好无损
        assert_eq!(
            fx.git_readonly_stdout_in(&reftable_repo, &["rev-parse", "refs/tags/keep"]),
            commit_a,
            "local tag refs/tags/keep MUST remain completely intact"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v1"]),
            commit_b,
            "remote tag refs/tags/v1 MUST remain untouched after rejection"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R4-P1-01：真实 `reftable` 仓库正常标签推送（单推与全推）与本地删除不再误判 `StaleState`，
/// 且若本地标签本身是符号引用，严格保留禁止解引用语义拒绝删除并保护目标标签。
#[test]
fn r5_p1_01_reftable_normal_tag_push_and_local_delete_succeed_and_reject_symref_tag() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r5-p1-01-reftable-ops");
    let reftable_repo = create_reftable_work_repo(&fx, "reftable-p1");
    let bare_a_url = fx.bare_a_url();
    let commit_b = fx.git_readonly_stdout_in(&reftable_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&reftable_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&reftable_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&reftable_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&reftable_repo, &["tag", "v-light", &commit_b]);
    fx.git_ok_in(
        &reftable_repo,
        &["tag", "-a", "v-ann", "-m", "reftable annotated tag", &commit_a],
    );
    let ann_oid = fx.git_readonly_stdout_in(&reftable_repo, &["rev-parse", "refs/tags/v-ann"]);
    assert_ne!(ann_oid, commit_a);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&reftable_repo)
            .await
            .expect("open reftable_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. reftable 单推轻量标签 v-light -> 必须成功（不再误判 StaleState）
        let push_single = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-light".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-light".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p1-01-push-single".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect("reftable single tag push must succeed without false StaleState");
        assert!(push_single.all_succeeded);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-light"]),
            commit_b
        );

        // 2. reftable 全量推送全部本地标签 [v-ann, v-light] -> 必须成功
        let push_all = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![
                    TagPushExpectedRef {
                        tag_name: "v-ann".to_string(),
                        object_oid: ann_oid.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-light".to_string(),
                        object_oid: commit_b.clone(),
                    },
                ],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-p1-01-push-all".to_string(),
                expected_state_version: push_single.snapshot.state_version,
            },
            |_| {},
        )
        .await
        .expect("reftable push all tags must succeed");
        assert!(push_all.all_succeeded);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-ann"]),
            ann_oid
        );

        // 3. reftable 本地删除轻量标签 v-light -> 必须成功（不再误判 StaleState），且远端 v-light 完好
        let del_light = commands::repo_tag_delete_local_in_state(
            &state,
            TagDeleteLocalRequest {
                repo_id: repo_id.clone(),
                name: "v-light".to_string(),
                expected_object_oid: commit_b.clone(),
                operation_id: "op-r5-p1-01-del-light".to_string(),
                expected_state_version: push_all.snapshot.state_version,
            },
        )
        .await
        .expect("reftable local tag delete must succeed without false StaleState");
        assert_eq!(del_light.deleted_tag_name, "v-light");
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-light"]),
            commit_b,
            "local tag delete must never touch remote tag"
        );

        // 4. 禁止解引用语义：在 reftable 仓库创建符号标签 refs/tags/v-sym -> refs/tags/v-ann，
        //    按目标 OID 请求删除 v-sym 必须被拒绝且被指向的 refs/tags/v-ann 完好无损
        fx.git_ok_in(
            &reftable_repo,
            &["symbolic-ref", "refs/tags/v-sym", "refs/tags/v-ann"],
        );
        let err_del_sym = commands::repo_tag_delete_local_in_state(
            &state,
            TagDeleteLocalRequest {
                repo_id: repo_id.clone(),
                name: "v-sym".to_string(),
                expected_object_oid: ann_oid.clone(),
                operation_id: "op-r5-p1-01-del-sym".to_string(),
                expected_state_version: del_light.snapshot.state_version,
            },
        )
        .await
        .expect_err("symbolic ref under refs/tags/ MUST be rejected without dereferencing");
        assert_eq!(err_del_sym.code, AppErrorCode::StaleState);
        assert_eq!(
            fx.git_readonly_stdout_in(&reftable_repo, &["rev-parse", "refs/tags/v-ann"]),
            ann_oid,
            "target tag refs/tags/v-ann MUST remain intact"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R2-P1-02：精确 refspec 与通配 refspec 严格遵循 Git 语义：
/// - `refs/tags/v1:v1` -> `refs/heads/v1`、`refs/heads/main:notes/test` -> `refs/heads/notes/test`；
/// - `+*:*` 保留通配模式 `*` 覆盖完整 `refs/*`（不收窄为 `refs/heads/*`），当其他远端配置 `+*:*` 时，
///   Tag Push / Tag Delete Remote / Remote Rename / Delete / Prune 全部正确拦截；
/// - 无法静态证明不重叠的多 `*` / 不对称 `*` 模式保守判冲突。
#[test]
fn r5_r2_p1_02_wildcard_star_refspec_and_exact_get_local_ref_normalization() {
    // 1. 纯规则验证：精确 vs 通配 vs 不可证明
    assert_eq!(
        extract_normalized_positive_fetch_dst("+refs/tags/v1:v1"),
        Some(NormalizedFetchDst::Exact("refs/heads/v1".to_string()))
    );
    assert_eq!(
        extract_normalized_positive_fetch_dst("+refs/heads/main:notes/test"),
        Some(NormalizedFetchDst::Exact("refs/heads/notes/test".to_string()))
    );
    assert_eq!(
        extract_normalized_positive_fetch_dst("+*:*"),
        Some(NormalizedFetchDst::Glob("*".to_string()))
    );
    let star_dst = extract_normalized_positive_fetch_dst("+*:*").expect("+*:* dst");
    assert!(refspec_dst_pattern_matches_ref(
        &star_dst,
        "refs/remotes/origin/tags/v1"
    ));
    assert!(refspec_dst_may_intersect_namespace(
        &star_dst,
        "refs/remotes/origin/"
    ));
    let unprovable = extract_normalized_positive_fetch_dst("+refs/*/*:refs/remotes/*/*")
        .expect("multi-star must yield Unprovable");
    assert!(matches!(unprovable, NormalizedFetchDst::Unprovable(_)));
    assert!(refspec_dst_pattern_matches_ref(
        &unprovable,
        "refs/remotes/origin/tags/v1"
    ));
    assert!(refspec_dst_may_intersect_namespace(
        &unprovable,
        "refs/remotes/origin/"
    ));

    // 2. 真实仓库集成：origin 映射 +refs/tags/*:refs/remotes/origin/tags/*，backup 配置 +*:*
    let fx = DualBareRemotesFixture::new("turret-w4a-r5-r2-p1-02-glob");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "backup", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v1", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v1"]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.origin.fetch",
            "+refs/tags/*:refs/remotes/origin/tags/*",
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.backup.fetch", "+*:*"],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // Tag Push 与 Tag Delete Remote 均必须因 backup 的 +*:* 覆盖 refs/remotes/origin/tags/v1 而被拒绝
        let err_push = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v1".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v1".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-r2-p1-02-star-push".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("other remote +*:* MUST block tag push");
        assert_eq!(err_push.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_push
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("overlapping_remote_fetch_refspec")
        );

        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap1");
        let err_del = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v1".to_string(),
                expected_remote_object_oid: commit_b.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-r2-p1-02-star-del".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("other remote +*:* MUST block tag delete remote");
        assert_eq!(err_del.code, AppErrorCode::InvalidInput);

        // 恢复 origin 为标准 fetch refspec，保留 backup 的 +*:*，验证 Rename / Delete / Prune 全部拒绝
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "--unset-all", "remote.origin.fetch"],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );
        let list_r = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes");
        let origin_fp = list_r
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();

        let err_ren = commands::repo_remote_rename_in_state(
            &state,
            RemoteRenameRequest {
                repo_id: repo_id.clone(),
                old_name: "origin".to_string(),
                new_name: "upstream".to_string(),
                expected_config_fingerprint: origin_fp.clone(),
                operation_id: "op-r5-r2-p1-02-star-rename".to_string(),
                expected_state_version: list_r.state_version,
            },
        )
        .await
        .expect_err("other remote +*:* MUST block remote rename");
        assert_eq!(err_ren.code, AppErrorCode::InvalidInput);

        let snap_before_del = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap_before_del");
        let err_rm = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: origin_fp.clone(),
                operation_id: "op-r5-r2-p1-02-star-delete".to_string(),
                expected_state_version: snap_before_del.state_version,
            },
        )
        .await
        .expect_err("other remote +*:* MUST block remote delete");
        assert_eq!(err_rm.code, AppErrorCode::InvalidInput);

        let snap_before_prune = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap_before_prune");
        let err_pr = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: origin_fp,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r5-r2-p1-02-star-prune".to_string(),
                expected_state_version: snap_before_prune.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("other remote +*:* MUST block remote prune");
        assert_eq!(err_pr.code, AppErrorCode::InvalidInput);

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-04：
/// 1) Git 2.46+ 外部 `include` 空 `pushurl=` 在前 + 主配置尾段仅有两条重复 `pushurl=A`（槽位 `[外部空值, 本地A, 本地A]`）：
///    写前必须拒绝且 `.git/config` 逐字节零修改，有效 Push URL 保持 `[A, A]` 而绝不因尾段删除重添漂移为 `[F]`；
/// 2) 存在 `insteadOf` 与 `pushInsteadOf` 重写规则及继承态时，写后完整有效 Fetch/Push URL 序列核验严格比对选中项与全部继承项，
///    正常编辑通过（`refreshFailed=false`），若写后复读前有效重写结果漂移（数量不变但值改变）必须检出并置 `refreshFailed=true`。
#[test]
fn r5_r1_p1_04_leading_external_empty_pushurl_trailing_duplicates_and_rewrite_post_check() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r5-p1-04-leading-inc");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    let inc_empty_path = fx.root.path().join("inc-leading-empty-pushurl.gitconfig");
    fs::write(&inc_empty_path, "[remote \"origin\"]\n\tpushurl =\n")
        .expect("write inc-leading-empty-pushurl");
    let git_config_path = fx.work_repo.join(".git").join("config");
    let base_config = fs::read_to_string(&git_config_path).expect("read base config");

    // 场景 1：主配置第一段 url=F + fetch -> include 空 pushurl= -> 主配置第二段仅有两条重复 pushurl=A
    let cfg_case1 = format!(
        "{base_config}\n[remote \"origin\"]\n\turl = {bare_b_url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[include]\n\tpath = {}\n[remote \"origin\"]\n\tpushurl = {bare_a_url}\n\tpushurl = {bare_a_url}\n",
        inc_empty_path.display()
    );
    fs::write(&git_config_path, &cfg_case1).expect("write case1 config");
    assert_eq!(
        read_effective_remote_url_bytes(&fx, &fx.work_repo, "origin", true),
        vec![bare_a_url.as_bytes().to_vec(), bare_a_url.as_bytes().to_vec()],
        "precondition: effective push URLs must be [A, A]"
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 1");
        let first_push_a_id = origin1
            .push_url_entries
            .iter()
            .find(|e| e.editable && e.display_url == bare_a_url)
            .expect("first local pushurl A")
            .entry_id
            .clone();

        let before_bytes = fs::read(&git_config_path).expect("read config bytes");
        let err_reject = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: Some(bare_a_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: Some(first_push_a_id),
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r5-p1-04-leading-empty-pushurl".to_string(),
                expected_state_version: list1.state_version,
            },
        )
        .await
        .expect_err("trailing duplicate pushurl with leading external empty pushurl MUST be rejected before write");
        assert_eq!(err_reject.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_reject
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("interleaved_duplicate_remote_url_rebuild_not_supported")
        );
        assert_eq!(
            fs::read(&git_config_path).expect("read config after reject"),
            before_bytes,
            "rejected edit must leave .git/config byte-for-byte untouched"
        );
        assert_eq!(
            read_effective_remote_url_bytes(&fx, &fx.work_repo, "origin", true),
            vec![bare_a_url.as_bytes().to_vec(), bare_a_url.as_bytes().to_vec()],
            "effective push URLs MUST remain [A, A] and NEVER become [F]"
        );

        // 场景 2：存在 insteadOf + pushInsteadOf 与继承态时的写后完整有效序列核验
        let cfg_rewrite = format!(
            "{base_config}\n[url \"https://fetch-rewritten.invalid/\"]\n\tinsteadOf = alias://\n[url \"ssh://push-rewritten.invalid/\"]\n\tpushInsteadOf = alias://\n[remote \"origin\"]\n\turl = alias://team/old.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        );
        fs::write(&git_config_path, &cfg_rewrite).expect("write rewrite config");

        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 2");
        let fetch_id = origin2.fetch_url_entries[0].entry_id.clone();

        // 2a) 正常修改 Fetch URL（alias://team/old.git -> alias://team/new.git），同时保持 Push 继承态：
        //     写后按 insteadOf / pushInsteadOf 核算完整 Fetch 与继承 Push 序列均应完全匹配（refreshFailed=false）
        let ok_rewrite = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some("alias://team/new.git".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some("alias://team/old.git".to_string()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r5-p1-04-rewrite-ok".to_string(),
                expected_state_version: list2.state_version,
            },
        )
        .await
        .expect("edit with insteadOf/pushInsteadOf must pass post-write full sequence check");
        assert!(
            !ok_rewrite.refresh_failed,
            "unexpected refresh_error: {:?}",
            ok_rewrite.refresh_error
        );
        assert_eq!(
            read_effective_remote_url_bytes(&fx, &fx.work_repo, "origin", false),
            vec![b"https://fetch-rewritten.invalid/team/new.git".to_vec()]
        );
        assert_eq!(
            read_effective_remote_url_bytes(&fx, &fx.work_repo, "origin", true),
            vec![b"ssh://push-rewritten.invalid/team/new.git".to_vec()]
        );

        // 2b) 写后复读前钩子篡改了 pushInsteadOf 指向另一主机（数量仍为 1 但实际有效 Push 序列发生变化）：
        //     即便在继承态且存在 rewrite，写后完整有效序列核验必须捕获并置 refreshFailed=true！
        let list3 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 3");
        let origin3 = list3
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 3");
        let fetch_id3 = origin3.fetch_url_entries[0].entry_id.clone();

        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();
        let cfg_path_hook = git_config_path.clone();
        // 写后复读前将远端 url 偷换成另一值（数量仍为 1，触发有效重写序列不匹配）
        let cfg_tampered_after = format!(
            "{base_config}\n[url \"https://fetch-rewritten.invalid/\"]\n\tinsteadOf = alias://\n[url \"ssh://push-rewritten.invalid/\"]\n\tpushInsteadOf = alias://\n[remote \"origin\"]\n\turl = alias://team/hijacked.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        );
        let tampered_resp = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some("alias://team/final.git".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some("alias://team/new.git".to_string()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id3),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin3.config_fingerprint.clone(),
                operation_id: "op-r5-p1-04-rewrite-drift".to_string(),
                expected_state_version: list3.state_version,
            },
            None,
            RemoteWriteTestHooks {
                before_post_write_metadata_read: Some(Box::new(move || {
                    fs::write(&cfg_path_hook, cfg_tampered_after)
                        .expect("tamper effective URL after write");
                })),
                ..Default::default()
            },
        )
        .await
        .expect("post-write check returns response flagging refreshFailed");
        assert!(
            tampered_resp.refresh_failed,
            "post-write check MUST detect full effective Fetch/Push sequence mismatch even under insteadOf/pushInsteadOf and inheritance"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-06：非 UTF-8 原始字节 URL 的写前拦截、无损原位补偿与原始字节篡改检出：
/// 1) 本地 Fetch URL 为 `[A, A, work/<E9>]` 时，编辑第一条 `A -> C` 需要整体重建，必须在写前拒绝且零修改（绝不把 `<E9>` 静默改写成 `EF BF BD`）；
/// 2) 本地 Fetch URL 为 `[A, work/<E9>]` 时，第 1 步原位改 `A -> C`、第 2 步 Push 失败：
///    - 正常补偿原位恢复 `A` 并逐字节无损保留 `work/<E9>` -> `rollbackSucceeded=true, partialWrite=false`；
///    - 若补偿窗口内 `work/<E9>` 被篡改为 `work/<EF BF BD>`（lossy 字符串完全相同但原始字节不同），
///      回滚终验必须按原始字节精准捕获，报告 `rollbackSucceeded=false, partialWrite=true` 与真实 `actualRemoteState`！
#[test]
fn r5_r1_p1_06_non_utf8_raw_bytes_url_rejected_on_rebuild_and_verified_losslessly_on_rollback() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r5-p1-06-non-utf8");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    let git_config_path = fx.work_repo.join(".git").join("config");
    let base_config_bytes = fs::read(&git_config_path).expect("read base config bytes");

    let mut non_utf8_url_bytes = b"/tmp/turret-non-utf8-work/".to_vec();
    non_utf8_url_bytes.push(0xE9);
    let mut replacement_char_url_bytes = b"/tmp/turret-non-utf8-work/".to_vec();
    replacement_char_url_bytes.extend_from_slice("\u{FFFD}".as_bytes());
    assert_eq!(
        String::from_utf8_lossy(&non_utf8_url_bytes),
        String::from_utf8_lossy(&replacement_char_url_bytes),
        "precondition: both byte sequences have identical lossy UTF-8 text"
    );
    assert_ne!(non_utf8_url_bytes, replacement_char_url_bytes);

    // 场景 1：[A, A, work/<E9>] 编辑第一条 A -> C 需要整体重建 -> 必须写前拒绝，零修改
    let mut cfg_dup_non_utf8 = base_config_bytes.clone();
    cfg_dup_non_utf8.extend_from_slice(
        format!(
            "\n[remote \"origin\"]\n\turl = {bare_a_url}\n\turl = {bare_a_url}\n\turl = "
        )
        .as_bytes(),
    );
    cfg_dup_non_utf8.extend_from_slice(&non_utf8_url_bytes);
    cfg_dup_non_utf8.extend_from_slice(b"\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n");
    fs::write(&git_config_path, &cfg_dup_non_utf8).expect("write dup non-utf8 config");

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 1");
        let first_a_id = origin1.fetch_url_entries[0].entry_id.clone();

        let err_non_utf8_rebuild = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(first_a_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r5-p1-06-reject-non-utf8-rebuild".to_string(),
                expected_state_version: list1.state_version,
            },
        )
        .await
        .expect_err("full rebuild when local URL list has non-UTF-8 bytes MUST be rejected before write");
        assert_eq!(err_non_utf8_rebuild.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_non_utf8_rebuild
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("non_utf8_remote_url_rebuild_not_supported")
        );
        assert_eq!(
            fs::read(&git_config_path).expect("read config after reject"),
            cfg_dup_non_utf8,
            "rejected non-UTF-8 rebuild must leave .git/config byte-for-byte untouched"
        );

        // 场景 2：[A, work/<E9>] 唯一 A 走原位替换，第 2 步 Push 失败触发回滚
        let mut cfg_unique_non_utf8 = base_config_bytes.clone();
        cfg_unique_non_utf8.extend_from_slice(
            format!("\n[remote \"origin\"]\n\turl = {bare_a_url}\n\turl = ").as_bytes(),
        );
        cfg_unique_non_utf8.extend_from_slice(&non_utf8_url_bytes);
        cfg_unique_non_utf8.extend_from_slice(b"\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n");
        fs::write(&git_config_path, &cfg_unique_non_utf8).expect("write unique non-utf8 config");

        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 2");
        let unique_a_id = origin2.fetch_url_entries[0].entry_id.clone();

        // 2a) 正常原位回滚：保留原始 0xE9 字节，验证 rollbackSucceeded=true, partialWrite=false
        let err_ok_rb = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_b_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(unique_a_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r5-p1-06-in-place-lossless-rb".to_string(),
                expected_state_version: list2.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_second_step_inject_error: Some(AppError::git_error(
                    "模拟第 2 步失败",
                    Some(1),
                    None,
                    Some("op-r5-p1-06-in-place-lossless-rb".to_string()),
                    None,
                    None,
                )),
                ..Default::default()
            },
        )
        .await
        .expect_err("step 2 failure triggers rollback");
        let d_ok = err_ok_rb.details.as_ref().expect("details ok");
        assert_eq!(d_ok["rollbackSucceeded"], serde_json::json!(true));
        assert_eq!(d_ok["partialWrite"], serde_json::json!(false));
        assert_eq!(
            read_effective_remote_url_bytes(&fx, &fx.work_repo, "origin", false),
            vec![bare_a_url.as_bytes().to_vec(), non_utf8_url_bytes.clone()],
            "non-UTF-8 raw byte 0xE9 MUST remain intact after in-place rollback"
        );

        // 2b) 模拟补偿窗口内 0xE9 被静默替换为 UTF-8 替换字符 EF BF BD（lossy 字符串相同，原始字节不同）：
        //     回滚核验必须按原始字节检测到差异，绝不谎报 rollbackSucceeded=true！
        let list3 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 3");
        let origin3 = list3
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 3");
        let unique_a_id3 = origin3.fetch_url_entries[0].entry_id.clone();

        let cfg_path_corrupt = git_config_path.clone();
        let mut cfg_corrupted_bytes = base_config_bytes.clone();
        cfg_corrupted_bytes.extend_from_slice(
            format!("\n[remote \"origin\"]\n\turl = {bare_a_url}\n\turl = ").as_bytes(),
        );
        cfg_corrupted_bytes.extend_from_slice(&replacement_char_url_bytes);
        cfg_corrupted_bytes
            .extend_from_slice(b"\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n");

        let err_corrupt_rb = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_b_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(unique_a_id3),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin3.config_fingerprint.clone(),
                operation_id: "op-r5-p1-06-detect-byte-corruption".to_string(),
                expected_state_version: list3.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_second_step_inject_error: Some(AppError::git_error(
                    "模拟第 2 步失败",
                    Some(1),
                    None,
                    Some("op-r5-p1-06-detect-byte-corruption".to_string()),
                    None,
                    None,
                )),
                before_compensation_spawn: Some(Box::new(move || {
                    // 模拟把原本的 work/<E9> 替换成 work/<EF BF BD>（同时把 Fetch 改回 A，看严格原始字节比对是否捕获）
                    fs::write(&cfg_path_corrupt, cfg_corrupted_bytes)
                        .expect("inject 0xE9 -> U+FFFD byte corruption");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("byte corruption 0xE9 -> EF BF BD must be detected on rollback verification");
        let d_corrupt = err_corrupt_rb.details.as_ref().expect("details corrupt");
        assert_eq!(d_corrupt["rollbackAttempted"], serde_json::json!(true));
        assert_eq!(
            d_corrupt["rollbackSucceeded"],
            serde_json::json!(false),
            "0xE9 -> EF BF BD byte mismatch MUST NOT falsely report rollbackSucceeded=true: {d_corrupt:?}"
        );
        assert_eq!(
            d_corrupt["partialWrite"],
            serde_json::json!(true),
            "0xE9 -> EF BF BD byte mismatch MUST report partialWrite=true: {d_corrupt:?}"
        );
        assert!(d_corrupt.get("rollbackError").is_some());
        assert!(d_corrupt.get("actualRemoteState").is_some());

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R4-P1-02：嵌套补偿（Step 1 Fetch A->C 成功 + Step 2 重复 Push [X, X] 在 `--unset-all` 后、`--add` 前取消）：
/// 内层仅恢复 Push 为 [X, X]，外层恢复 Fetch 为 A 并统一终验成功；
/// 最终回执必须干净一致：`rollbackSucceeded=true`、`partialWrite=false`，绝不残留 `rollbackError`、
/// 中间态 `actualRemoteState`（Fetch=C）或“未能安全恢复”等自相矛盾失败文案！
#[test]
fn r5_p1_02_nested_rollback_clears_inner_errors_when_outer_recovery_succeeds() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r5-p1-02-nested-rb");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    let bare_y = fx.root.path().join("bare-y.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fs::create_dir_all(&bare_y).expect("create bare_y");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    fx.git_ok_in(&bare_y, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();
    let bare_y_url = bare_y.to_string_lossy().into_owned();

    // origin: Fetch=[A], Push=[X, X]（重复 Push URL 强制 Step 2 走 --unset-all + --add 整体重建）
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.pushurl", &bare_b_url],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.pushurl", &bare_b_url],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        let list0 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes");
        let origin0 = list0
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin");
        let fetch_a_id = origin0.fetch_url_entries[0].entry_id.clone();
        let push_x1_id = origin0.push_url_entries[0].entry_id.clone();

        let cancel_tok = CancellationToken::new();
        let cancel_for_hook = cancel_tok.clone();
        let err = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_y_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: Some(bare_b_url.clone()),
                target_fetch_url_entry_id: Some(fetch_a_id),
                target_push_url_entry_id: Some(push_x1_id),
                expected_config_fingerprint: origin0.config_fingerprint.clone(),
                operation_id: "op-r5-p1-02-nested-cancel".to_string(),
                expected_state_version: list0.state_version,
            },
            Some(&cancel_tok),
            RemoteWriteTestHooks {
                // 在 Step 2 清空 Push URL 之后、首个 --add 之前取消操作，触发内层恢复 Push + 外层恢复 Fetch 的完整嵌套补偿
                after_rebuild_unset_before_add: Some(Box::new(move || {
                    cancel_for_hook.cancel();
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("cancel between pushurl unset-all and add must return error with clean outer rollback receipt");

        assert_eq!(err.code, AppErrorCode::Cancelled);
        let d = err.details.as_ref().expect("rollback details");
        assert_eq!(d["rollbackAttempted"], serde_json::json!(true));
        assert_eq!(d["rollbackSucceeded"], serde_json::json!(true));
        assert_eq!(d["partialWrite"], serde_json::json!(false));
        assert!(
            d.get("rollbackError").is_none(),
            "outer rollback success MUST NOT retain stale inner rollbackError: {d:?}"
        );
        assert!(
            d.get("actualRemoteState").is_none(),
            "outer rollback success MUST NOT retain intermediate actualRemoteState (Fetch=C): {d:?}"
        );
        assert!(
            !err.message.contains("未能安全恢复") && !err.message.contains("部分配置变更"),
            "outer rollback success MUST NOT retain contradictory inner failure message: {}",
            err.message
        );

        // 验证仓库真实配置已完整恢复为 Fetch=[A], Push=[X, X]
        assert_eq!(
            read_effective_remote_url_bytes(&fx, &fx.work_repo, "origin", false),
            vec![bare_a_url.as_bytes().to_vec()]
        );
        assert_eq!(
            read_effective_remote_url_bytes(&fx, &fx.work_repo, "origin", true),
            vec![bare_b_url.as_bytes().to_vec(), bare_b_url.as_bytes().to_vec()]
        );

        let _ = state.close_repo(&repo_id).await;
    });
}
