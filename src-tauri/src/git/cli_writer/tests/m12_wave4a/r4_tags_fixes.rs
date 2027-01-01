//! M1.2 Wave 4A 第 4 轮（Tags & Checkout）精准回归测试：
//! 覆盖 `W4A-R1-P1-08`（后端 `tags/<name>` 简写与同名本地分支优先）、
//! `W4A-R3-P1-01`（partial clone 目标对象确实缺失时不触发 promisor 懒加载且不写本地 ODB、Git 2.40–2.44 跳过探测返回 `targetType: null`）、
//! `W4A-R1-P1-10`（普通部分成功路径完整应用 `Created` 项复查并检出 `post-receive` 漂移、删除被拒绝且复查失败无自相矛盾文案）、
//! `W4A-R2-P1-02`（其他远端简写 fetch 目标规范化与符号引用链自定义映射独占校验，及 Rename/Delete/Prune 共用规范化）。

use super::*;
use crate::repo_manager::sha256_hex;
use std::collections::BTreeMap;

/// 递归采集目录内全部常规文件的 `(相对路径, 字节长度, SHA-256)` 确定性快照（用于验证本地 ODB 零新增/零改动）
fn snapshot_dir_tree_digest(root: &Path) -> BTreeMap<String, (u64, String)> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<String, (u64, String)>) {
        let Ok(rd) = fs::read_dir(cur) else {
            return;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                walk(base, &path, out);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(base)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = fs::read(&path).expect("read object file bytes");
                out.insert(rel, (bytes.len() as u64, sha256_hex(&bytes)));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// 纯本地离线判定指定对象 OID 是否存在于仓库 `.git/objects`（检查松散对象与全部 `.pack`/`.idx`，
/// 全版本 Git >= 2.40 兼容且绝不依赖 Git 2.45+ `--no-lazy-fetch` 参数，亦绝不触发 promisor 懒加载，W4A-R3-P1-01）
fn local_odb_contains_oid_offline(
    fx: &DualBareRemotesFixture,
    repo_dir: &Path,
    oid_lower: &str,
) -> bool {
    let objects_dir = repo_dir.join(".git").join("objects");
    if oid_lower.len() >= 4 {
        let loose_path = objects_dir.join(&oid_lower[..2]).join(&oid_lower[2..]);
        if loose_path.is_file() {
            return true;
        }
    }
    let pack_dir = objects_dir.join("pack");
    let Ok(rd) = fs::read_dir(&pack_dir) else {
        return false;
    };
    let mut envs = fx.isolated_git_envs();
    envs.push((OsString::from("GIT_OPTIONAL_LOCKS"), OsString::from("0")));
    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        let path_str = path.to_string_lossy().into_owned();
        let out = build_isolated_test_git_cmd(
            &fx.env_state,
            repo_dir,
            &["--no-optional-locks", "verify-pack", "-v", "--", &path_str],
            &envs,
        )
        .output()
        .expect("run offline git verify-pack -v");
        assert!(
            out.status.success(),
            "offline git verify-pack -v on '{}' must succeed: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        if stdout.lines().any(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|tok| tok.eq_ignore_ascii_case(oid_lower))
        }) {
            return true;
        }
    }
    false
}

/// W4A-R1-P1-08（后端收口）：
/// 1) `tags/<name>` 简写（无同名本地分支）缺少 `expectedTargetOid` 时同样被拒绝；
/// 2) 同名本地分支与标签共存时，短名检出保留本地分支优先语义（不要求 `expectedTargetOid`），
///    显式 `refs/tags/<name>` 携带确认 `expectedTargetOid` 可检出标签进入 Detached HEAD。
#[test]
fn r4_p1_08_checkout_tags_shorthand_requires_oid_and_local_branch_takes_priority() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r4-p1-08-backend");
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    // 仅存在标签 v-only-tag（无同名本地分支）
    fx.git_ok_in(&fx.work_repo, &["tag", "-a", "v-only-tag", "-m", "only tag", &commit_a]);
    // 同名本地分支 release（指向 commit_b）与标签 refs/tags/release（指向 commit_a）并存
    fx.git_ok_in(&fx.work_repo, &["branch", "release", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "-a", "release", "-m", "release tag", &commit_a]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. tags/<name> 简写缺少 expectedTargetOid -> 拒绝
        let err_shorthand = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "tags/v-only-tag".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r4-p1-08-tags-shorthand-no-oid".to_string(),
                expected_state_version: snap0.state_version,
                expected_target_oid: None,
            },
        )
        .await
        .expect_err("tags/<name> shorthand without expectedTargetOid must fail");
        assert_eq!(err_shorthand.code, AppErrorCode::InvalidInput);

        // 2. 同名本地分支 release 与标签 release 并存：短名 release 优先检出本地分支，不要求 expectedTargetOid
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap1");
        let ok_local = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "release".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r4-p1-08-local-priority".to_string(),
                expected_state_version: snap1.state_version,
                expected_target_oid: None,
            },
        )
        .await
        .expect("short name colliding with local branch must keep local branch priority");
        assert_eq!(ok_local.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(ok_local.snapshot.head_branch.as_deref(), Some("release"));
        assert_eq!(ok_local.snapshot.head_oid.as_deref(), Some(commit_b.as_str()));

        // 3. 显式 refs/tags/release 携带确认 peeled OID -> 检出标签进入 Detached HEAD
        let ok_tag = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/tags/release".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r4-p1-08-explicit-tag".to_string(),
                expected_state_version: ok_local.snapshot.state_version,
                expected_target_oid: Some(commit_a.clone()),
            },
        )
        .await
        .expect("explicit refs/tags/release with expectedTargetOid must detach to tag commit");
        assert_eq!(ok_tag.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(ok_tag.snapshot.head_oid.as_deref(), Some(commit_a.as_str()));

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R3-P1-01：
/// 1) 版本策略校验：仅 Git >= 2.45 支持 `--no-lazy-fetch` / `GIT_NO_LAZY_FETCH=1`，Git 2.40–2.44 及未知版本一律返回 false；
/// 2) 真实 partial clone（`--filter=blob:none`）中准备删除仅远端存在、目标提交/blob 均在本地 ODB 确实缺失的标签：
///    - 即使 promisor 远端在线，也不得触发 promisor 懒加载 fetch，本地 `.git/objects` 逐字节快照前后完全一致；
///    - 实际访问端点严格锁定在 `pushUrl`，绝不回访 `fetchUrl`/promisor；
///    - 返回 `existsOnRemote = true`、完整 `remoteObjectOid` / `peeledTargetOid` 与 `targetType = None`；
/// 3) 模拟 Git 2.40 / 2.44 及版本未知时，即使目标对象位于本地也跳过可选探测并返回 `targetType = None`。
#[test]
fn r4_r3_p1_01_prepare_tag_delete_remote_partial_clone_never_lazy_fetches_and_respects_git_2_40_to_2_44() {
    assert!(!git_version_supports_reliable_no_lazy_fetch(Some((2, 40))));
    assert!(!git_version_supports_reliable_no_lazy_fetch(Some((2, 44))));
    assert!(!git_version_supports_reliable_no_lazy_fetch(None));
    assert!(git_version_supports_reliable_no_lazy_fetch(Some((2, 45))));
    assert!(git_version_supports_reliable_no_lazy_fetch(Some((2, 54))));

    let fx = DualBareRemotesFixture::new("turret-w4a-r4-r3-p1-01-partial");
    // 开启 bare_a（promisor 源）partial clone 过滤支持并推送基线提交
    fx.git_ok_in(&fx.bare_a, &["config", "uploadpack.allowfilter", "true"]);
    fx.git_ok_in(&fx.bare_a, &["config", "uploadpack.allowanysha1inwant", "true"]);
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    // 在基线提交里附带一个较大文本文件，用于后续在 partial clone 中构造“缺失原始 blob 的删除项 + 相似新增项”暂存状态，
    // 验证 prepare_tag_delete_remote 彻底不执行完整 git status（避免 Git 2.40–2.44 重命名检测隐式拉取缺失对象，W4A-R3-P1-01）
    let rename_base_body =
        "partial-clone rename detection probe line 01\npartial-clone rename detection probe line 02\npartial-clone rename detection probe line 03\npartial-clone rename detection probe line 04\n";
    fs::write(fx.work_repo.join("rename-src.txt"), rename_base_body)
        .expect("write rename-src.txt");
    fx.git_ok_in(&fx.work_repo, &["add", "rename-src.txt"]);
    fx.git_ok_in(&fx.work_repo, &["commit", "-m", "feat: add rename-src for partial clone"]);
    let commit_base = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let rename_src_blob_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD:rename-src.txt"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "-a", "v-local-present", "-m", "present locally", &commit_base]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-local-present"]);

    // 克隆一个真实 partial clone 工作仓（--filter=blob:none --no-checkout，使 rename-src.txt 的 blob 保持缺失在 promisor 远端）
    let partial_work = fx.root.path().join("partial-work");
    let bare_a_file_url = format!("file://{}", bare_a_url);
    fx.git_ok_in(
        fx.root.path(),
        &[
            "clone",
            "--template=",
            "--filter=blob:none",
            "--no-checkout",
            &bare_a_file_url,
            &partial_work.to_string_lossy(),
        ],
    );
    fx.configure_repo(&partial_work);
    // 先仅将 index 对齐到 HEAD（工作区零检出，不触发重命名检测，确保 open_repo 期间也不拉取 rename-src.txt blob）
    fx.git_ok_in(&partial_work, &["read-tree", "HEAD"]);
    assert!(
        !local_odb_contains_oid_offline(&fx, &partial_work, &rename_src_blob_oid),
        "rename-src.txt blob MUST be absent in partial_work local ODB before open_repo"
    );

    // 在另一独立工作仓（work_repo）新增一个 partial_work 本地完全没有的提交 C 与远端独有附注标签 v-remote-only，
    // 同时推送到 bare_a（promisor）与 bare_b（显式 pushUrl 端点）
    fs::write(fx.work_repo.join("remote-only.bin"), b"remote-only payload for partial clone\n")
        .expect("write remote-only.bin");
    fx.git_ok_in(&fx.work_repo, &["add", "remote-only.bin"]);
    fx.git_ok_in(&fx.work_repo, &["commit", "-m", "feat: commit C absent in partial clone"]);
    let commit_c = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-remote-only", "-m", "tag pointing to commit C", &commit_c],
    );
    let tag_obj_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-remote-only"]);
    assert_ne!(tag_obj_oid, commit_c, "annotated tag object OID must differ from peeled commit C");

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "push-endpoint", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main", "refs/tags/v-remote-only"]);
    fx.git_ok_in(&fx.work_repo, &["push", "push-endpoint", "main", "refs/tags/v-local-present", "refs/tags/v-remote-only"]);

    // 将 partial_work 的 origin.pushurl 显式指向 bare_b（测试仅访问锁定 pushUrl 端点，不向 promisor origin/bare_a 懒加载）
    fx.git_ok_in(
        &partial_work,
        &["config", "--local", "remote.origin.pushurl", &bare_b_url],
    );

    // 前置确证：commit_c 与 tag_obj_oid 在 partial_work 本地 ODB 中均不存在（纯离线检查，全版本 Git >= 2.40 兼容）
    assert!(
        !local_odb_contains_oid_offline(&fx, &partial_work, &commit_c),
        "commit_c MUST be absent from partial_work local ODB before test"
    );
    assert!(
        !local_odb_contains_oid_offline(&fx, &partial_work, &tag_obj_oid),
        "tag_obj_oid MUST be absent from partial_work local ODB before test"
    );

    // 给 promisor (origin fetch URL) 安装诱饵 uploadpack：在 open_repo 之后任意企图经 promisor 懒加载对象（无论是 status 重命名检测还是 cat-file）都会留下痕迹并失败
    let promisor_log = fx.root.path().join("promisor-hit.log");
    let trap_uploadpack = fx.root.path().join("trap-upload-pack.sh");
    fs::write(
        &trap_uploadpack,
        format!(
            "#!/bin/sh\necho PROMISOR_FETCH_TRIGGERED >> \"{}\"\nexit 99\n",
            promisor_log.display()
        ),
    )
    .expect("write trap uploadpack");
    crate::platform::set_executable_permissions(&trap_uploadpack)
        .expect("chmod trap uploadpack");

    let objects_dir = partial_work.join(".git").join("objects");

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&partial_work).await.expect("open partial_work");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        // 在 open_repo 完成后，向暂存区构造“缺失原始 blob 的删除项（rename-src.txt）+ 相似新增项（rename-dst.txt）”
        // 若 prepare_tag_delete_remote 仍调用完整 git status，重命名检测会立刻触发 promisor 拉取或报错；
        // 随后采集 ODB 基准并启用 promisor 诱饵，验证 prepare_tag_delete_remote 全程零 status、零 promisor 懒加载！
        fx.git_ok_in(&partial_work, &["rm", "--cached", "--", "rename-src.txt"]);
        fs::write(
            partial_work.join("rename-dst.txt"),
            format!("{rename_base_body}extra line 05\n"),
        )
        .expect("write rename-dst.txt");
        fx.git_ok_in(&partial_work, &["add", "rename-dst.txt"]);
        let odb_before = snapshot_dir_tree_digest(&objects_dir);
        assert!(
            !local_odb_contains_oid_offline(&fx, &partial_work, &rename_src_blob_oid),
            "rename_src_blob_oid MUST remain absent in local ODB before prepare_tag_delete_remote"
        );
        fx.git_ok_in(
            &partial_work,
            &[
                "config",
                "--local",
                "remote.origin.uploadpack",
                &trap_uploadpack.to_string_lossy(),
            ],
        );

        // 阶段 A：在暂存区含“缺失 blob 删除 + 相似新增”且 promisor 被诱饵拦截的条件下，调用 prepare_tag_delete_remote
        let prep_missing = commands::repo_prepare_tag_delete_remote_in_state(
            &state,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                tag_name: "v-remote-only".to_string(),
                operation_id: "op-r4-r3-p1-01-partial-missing".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
        )
        .await
        .expect("prepare_tag_delete_remote on partial clone missing object must succeed without status or lazy fetch");

        assert!(prep_missing.exists_on_remote);
        assert_eq!(prep_missing.push_url, bare_b_url, "must query locked pushUrl endpoint");
        assert_eq!(prep_missing.remote_object_oid.as_deref(), Some(tag_obj_oid.as_str()));
        assert_eq!(prep_missing.peeled_target_oid.as_deref(), Some(commit_c.as_str()));
        assert_eq!(
            prep_missing.target_type, None,
            "missing object in partial clone must return targetType: null without lazy fetch"
        );
        assert!(
            !promisor_log.exists(),
            "promisor upload-pack must NEVER be invoked (neither by git status rename detection nor by cat-file)"
        );

        let odb_after_a = snapshot_dir_tree_digest(&objects_dir);
        assert_eq!(
            odb_after_a, odb_before,
            "local .git/objects MUST remain byte-for-byte identical (zero lazy-fetched objects written)"
        );
        assert!(
            !local_odb_contains_oid_offline(&fx, &partial_work, &commit_c),
            "commit_c MUST still be absent after prepare_tag_delete_remote"
        );
        assert!(
            !local_odb_contains_oid_offline(&fx, &partial_work, &rename_src_blob_oid),
            "rename_src_blob_oid MUST still be absent after prepare_tag_delete_remote (proves no full git status rename detection ran)"
        );

        // 阶段 B：对本地已存在对象（v-local-present -> commit_base），按当前宿主实际 Git 版本对齐断言：
        // - 真实宿主 Git >= 2.45 返回 Some("commit")；真实 Git 2.40–2.44 返回 None；
        // - 模拟 Git 2.40 / 2.44 及版本未知时，无论宿主版本均必须跳过探测返回 None！
        let host_git_ver = parse_git_version_major_minor(
            &fx.git_readonly_stdout_in(&partial_work, &["--version"]),
        );
        let prep_local_host = prepare_tag_delete_remote_for_session_with_hooks(
            &handle,
            &session,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                tag_name: "v-local-present".to_string(),
                operation_id: "op-r4-r3-p1-01-local-host".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
            &[],
            None,
            PrepareTagDeleteRemoteTestHooks::default(),
        )
        .await
        .expect("prepare local-present tag on host Git");
        let expected_host_target_type = if git_version_supports_reliable_no_lazy_fetch(host_git_ver)
        {
            Some("commit")
        } else {
            None
        };
        assert_eq!(
            prep_local_host.target_type.as_deref(),
            expected_host_target_type,
            "host Git {host_git_ver:?} must match production no-lazy-fetch capability semantics"
        );
        assert!(
            !promisor_log.exists(),
            "promisor upload-pack must remain untouched on local-present tag probe"
        );
        assert_eq!(
            snapshot_dir_tree_digest(&objects_dir),
            odb_before,
            "ODB digest must remain byte-for-byte identical after stage B"
        );

        for (label, sim_ver) in [
            ("git-2-40", Some((2, 40))),
            ("git-2-44", Some((2, 44))),
            ("git-unknown", None),
        ] {
            let prep_old = prepare_tag_delete_remote_for_session_with_hooks(
                &handle,
                &session,
                PrepareTagDeleteRemoteRequest {
                    repo_id: repo_id.clone(),
                    remote_name: "origin".to_string(),
                    tag_name: "v-local-present".to_string(),
                    operation_id: format!("op-r4-r3-p1-01-{label}"),
                    auth_mode: SyncAuthMode::NonInteractive,
                },
                &[],
                None,
                PrepareTagDeleteRemoteTestHooks {
                    simulated_git_version: Some(sim_ver),
                    ..Default::default()
                },
            )
            .await
            .expect("prepare on Git 2.40-2.44 / unknown version must succeed");
            assert_eq!(
                prep_old.target_type, None,
                "{label} cannot reliably disable lazy-fetch and MUST skip optional type probe returning targetType: null"
            );
            assert_eq!(
                prep_old.peeled_target_oid.as_deref(),
                Some(commit_base.as_str())
            );
        }

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-10：
/// 1) 普通部分成功（v-created 创建成功 + v-conflict 被拒绝）中，远端 `post-receive` 将 v-created 改指向另一提交：
///    复查结果不得跳过 Created 项，必须在 v-created 的 `reason` 与汇总 `diagnostic_output` 中明确呈现远端漂移（保留原始 Created 状态）；
/// 2) 普通部分成功且远端复查失败时，所有项（含 Created 项）均标注复查未确认，且汇总诊断严禁谎称“已完成对账”；
/// 3) 删除远端标签被明确拒绝且远端复查失败时，绝不同时出现“已完成核实”与“远端只读核实失败”。
#[test]
fn r4_p1_10_partial_success_reconciles_created_drift_and_rejected_delete_probe_failure_has_no_contradiction() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r4-p1-10-reconcile");
    let bare_a_url = fx.bare_a_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    // 远端已有 v-conflict 指向 commit_a，本地将其改指 commit_b 制造推送拒绝；同时本地新建 v-created 指向 commit_b
    fx.git_ok_in(&fx.work_repo, &["tag", "v-conflict", &commit_a]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-conflict"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-conflict", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-created", &commit_b]);

    // 在 bare_a 安装 post-receive 钩子：当 v-created 被创建后，模拟远端发布自动化将其改指向 commit_a
    let bare_hooks = fx.bare_a.join("hooks");
    fs::create_dir_all(&bare_hooks).expect("create bare_a hooks dir");
    let post_receive = bare_hooks.join("post-receive");
    fs::write(
        &post_receive,
        format!(
            "#!/bin/sh\nif git rev-parse --verify -q refs/tags/v-created >/dev/null 2>&1; then\n  git update-ref refs/tags/v-created {commit_a}\nfi\nexit 0\n"
        ),
    )
    .expect("write post-receive hook");
    crate::platform::set_executable_permissions(&post_receive).expect("chmod post-receive");

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        // 1. 普通部分成功 + post-receive 漂移：Created 项必须保留原始状态并在 reason 与 diagnostic_output 体现漂移
        let partial = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![
                    TagPushExpectedRef {
                        tag_name: "v-conflict".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-created".to_string(),
                        object_oid: commit_b.clone(),
                    },
                ],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p1-10-post-receive-drift".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect("partial push with post-receive drift returns structured response");
        assert!(!partial.all_succeeded);
        assert!(partial.has_rejected);

        let created_item = partial
            .ref_results
            .iter()
            .find(|r| r.tag_name == "v-created")
            .expect("v-created result");
        assert_eq!(
            created_item.status,
            TagPushRefStatus::Created,
            "original porcelain Created status must be preserved"
        );
        let created_reason = created_item.reason.as_deref().unwrap_or("");
        assert!(
            created_reason.contains("漂移")
                && created_reason.contains(&commit_b[..12])
                && created_reason.contains(&commit_a[..12]),
            "Created item MUST carry post-receive drift reconciliation details (expected commit_b, observed commit_a), got: {created_reason}"
        );
        assert!(
            partial.diagnostic_output.contains("refs/tags/v-created")
                && partial.diagnostic_output.contains("漂移"),
            "diagnostic_output must surface post-receive drift on v-created: {}",
            partial.diagnostic_output
        );

        // 移除 post-receive，测试 2：普通部分成功但只读复查探针失败 -> Created 项同样标注未确认，诊断绝不宣称“已完成对账”
        let _ = fs::remove_file(&post_receive);
        fx.git_ok_in(&fx.work_repo, &["tag", "v-created-2", &commit_b]);
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap1");
        let partial_probe_fail = tag_push_for_session_with_hooks(
            &handle,
            &session,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![
                    TagPushExpectedRef {
                        tag_name: "v-conflict".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-created".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-created-2".to_string(),
                        object_oid: commit_b.clone(),
                    },
                ],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p1-10-partial-probe-fail".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                inject_reconcile_probe_error: Some("simulated ls-remote failure".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("partial push with failed probe returns structured response");
        let created2_reason = partial_probe_fail
            .ref_results
            .iter()
            .find(|r| r.tag_name == "v-created-2")
            .and_then(|r| r.reason.as_deref())
            .unwrap_or("");
        assert!(
            created2_reason.contains("远端只读核实失败") && created2_reason.contains("未确认"),
            "Created item must also reflect unconfirmed probe failure: {created2_reason}"
        );
        assert!(
            !partial_probe_fail.diagnostic_output.contains("已完成只读远端对账")
                && !partial_probe_fail.diagnostic_output.contains("已完成核实"),
            "failed probe diagnostic must NOT claim reconciliation completed: {}",
            partial_probe_fail.diagnostic_output
        );

        // 3. 远端删除被明确拒绝（update hook 拒绝删除）且只读复查失败：严禁同时出现“已完成核实”和“远端只读核实失败”
        let update_hook = bare_hooks.join("update");
        fs::write(
            &update_hook,
            "#!/bin/sh\necho \"protected tag cannot be deleted\" >&2\nexit 1\n",
        )
        .expect("write bare update hook");
        crate::platform::set_executable_permissions(&update_hook).expect("chmod update hook");

        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap2");
        let del_rej_probe_fail = tag_delete_remote_for_session_with_hooks(
            &handle,
            &session,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-conflict".to_string(),
                expected_remote_object_oid: commit_a.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-p1-10-del-rej-probe-fail".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                inject_reconcile_probe_error: Some("simulated post-reject probe error".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("rejected remote tag delete returns structured response");
        assert!(!del_rej_probe_fail.deleted);
        assert_eq!(del_rej_probe_fail.ref_result.status, TagPushRefStatus::Rejected);
        assert!(
            del_rej_probe_fail.diagnostic_output.contains("远端只读核实失败"),
            "diagnostic must report probe failure: {}",
            del_rej_probe_fail.diagnostic_output
        );
        assert!(
            !del_rej_probe_fail.diagnostic_output.contains("已完成")
                && !del_rej_probe_fail.diagnostic_output.contains("完成拒绝后只读核实"),
            "rejected delete with failed probe must NOT simultaneously claim verification succeeded: {}",
            del_rej_probe_fail.diagnostic_output
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R2-P1-02：
/// 1) 规范化简写 fetch 目标（`remotes/origin/tags/v1` -> `refs/remotes/origin/tags/v1`）；
/// 2) 其他远端以简写 refspec 指向目标远端标签追踪路径时，Tag Push 与 Tag Delete Remote 均必须拒绝；
/// 3) 目标远端追踪路径的符号引用链落入其他远端自定义 fetch 目标时，Tag Push 与 Tag Delete Remote 均必须拒绝；
/// 4) 相同规范化逻辑共用覆盖 Remote Rename / Delete / Prune。
#[test]
fn r4_r2_p1_02_other_remote_shorthand_dst_and_symref_chain_blocked_across_tags_and_remotes() {
    assert_eq!(
        normalize_fetch_refspec_dst("refs/heads/main", "remotes/origin/tags/v1"),
        "refs/remotes/origin/tags/v1"
    );
    assert_eq!(
        normalize_fetch_refspec_dst("refs/heads/main", "heads/main"),
        "refs/heads/main"
    );
    assert_eq!(
        normalize_fetch_refspec_dst("refs/tags/v1", "tags/v1"),
        "refs/tags/v1"
    );
    // W4A-R2-P1-02：精确映射严格按 Git get_local_ref() 规则解析，通配映射保留原始模式展开
    assert_eq!(
        normalize_fetch_refspec_dst("refs/tags/v1", "v1"),
        "refs/heads/v1"
    );
    assert_eq!(
        normalize_fetch_refspec_dst("refs/heads/main", "notes/test"),
        "refs/heads/notes/test"
    );
    assert_eq!(normalize_fetch_refspec_dst("*", "*"), "*");

    let fx = DualBareRemotesFixture::new("turret-w4a-r4-r2-p1-02-norm");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "backup", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v1", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-sym", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v1", "refs/tags/v-sym"]);

    // origin 将 tags 追踪到 refs/remotes/origin/tags/*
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
    // backup 使用简写（无 refs/ 前缀）指向 remotes/origin/tags/v1 与 remotes/origin/tags/alias
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.backup.fetch",
            "+refs/heads/main:remotes/origin/tags/v1",
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.backup.fetch",
            "+refs/heads/main:remotes/origin/tags/alias",
        ],
    );
    // 在 origin 追踪目录下创建指向另一远端自定义目标的符号引用：refs/remotes/origin/tags/v-sym -> refs/remotes/origin/tags/alias
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/tags/v-sym",
            "refs/remotes/origin/tags/alias",
        ],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. Tag Push v1：命中 backup 简写 remotes/origin/tags/v1 -> 必须拒绝
        let err_push_short = commands::repo_tag_push_with_sink_in_state(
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
                operation_id: "op-r4-r2-p1-02-push-shorthand".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("other remote shorthand remotes/origin/tags/v1 must block tag push");
        assert_eq!(err_push_short.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_push_short
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("overlapping_remote_fetch_refspec")
        );

        // 2. Tag Delete Remote v1：同样拒绝
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap1");
        let err_del_short = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v1".to_string(),
                expected_remote_object_oid: commit_b.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-r2-p1-02-del-shorthand".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("other remote shorthand remotes/origin/tags/v1 must block tag delete remote");
        assert_eq!(err_del_short.code, AppErrorCode::InvalidInput);

        // 3. 符号引用链落入其他远端自定义映射：Tag Push v-sym 与 Tag Delete Remote v-sym 均必须拒绝
        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap2");
        let err_push_sym = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-sym".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-sym".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-r2-p1-02-push-symref-chain".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("symref chain resolving to another remote's custom fetch target must block tag push");
        assert_eq!(err_push_sym.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_push_sym
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("overlapping_remote_fetch_refspec")
        );

        let snap3 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap3");
        let err_del_sym = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-sym".to_string(),
                expected_remote_object_oid: commit_b.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-r2-p1-02-del-symref-chain".to_string(),
                expected_state_version: snap3.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("symref chain resolving to another remote's custom fetch target must block tag delete remote");
        assert_eq!(err_del_sym.code, AppErrorCode::InvalidInput);

        // 4. 共用规范化逻辑覆盖 Rename / Delete / Prune：
        //    先移除 origin 的自定义 tag fetch refspec（使 origin 本身保持标准 fetch），保留 backup 的简写 remotes/origin/tags/v1
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--unset-all",
                "remote.origin.fetch",
            ],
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
        fx.git_ok_in(
            &fx.work_repo,
            &["update-ref", "--no-deref", "-d", "refs/remotes/origin/tags/v-sym"],
        );

        let list_remotes = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes");
        let origin_fp = list_remotes
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();

        let err_rename = commands::repo_remote_rename_in_state(
            &state,
            RemoteRenameRequest {
                repo_id: repo_id.clone(),
                old_name: "origin".to_string(),
                new_name: "upstream".to_string(),
                expected_config_fingerprint: origin_fp.clone(),
                operation_id: "op-r4-r2-p1-02-rename-shorthand".to_string(),
                expected_state_version: list_remotes.state_version,
            },
        )
        .await
        .expect_err("other remote shorthand remotes/origin/... must block remote rename");
        assert_eq!(err_rename.code, AppErrorCode::InvalidInput);

        let snap_before_del = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap_before_del");
        let err_delete = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: origin_fp.clone(),
                operation_id: "op-r4-r2-p1-02-delete-shorthand".to_string(),
                expected_state_version: snap_before_del.state_version,
            },
        )
        .await
        .expect_err("other remote shorthand remotes/origin/... must block remote delete");
        assert_eq!(err_delete.code, AppErrorCode::InvalidInput);

        let snap_before_prune = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap_before_prune");
        let err_prune = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: origin_fp,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r4-r2-p1-02-prune-shorthand".to_string(),
                expected_state_version: snap_before_prune.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("other remote shorthand remotes/origin/... must block remote prune");
        assert_eq!(err_prune.code, AppErrorCode::InvalidInput);

        let _ = state.close_repo(&repo_id).await;
    });
}
