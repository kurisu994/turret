//! M1.2 Wave 4A 第 7 轮收口（1 P0 + 2 P1 残余）精准确定性回归测试套件：
//! - `W4A-R5-P0-01`（P0）：
//!   1) 读写可见性差异：远端 `uploadpack.hideRefs` 仅隐藏读取侧 `ls-remote`，但 `receive-pack` 仍可见远端分支
//!      `refs/heads/refs/tags/<name>`，推送侧 `--dry-run --porcelain` 必须写前检出目标偏移并拒绝（零写入、远端分支不快进）；
//!   2) 批次间候选变化：多批次推送在第 1 批完成后、第 2 批启动前远端新增第 2 批标签对应的冲突分支，
//!      第 2 批启动前干跑预检必须拒绝该批次、保持冲突分支不被快进，并复用前批只读对账逻辑完整回报前批与未启动目标；
//! - `W4A-R5-P1-02`（P1）：
//!   非 UTF-8 原始字节标签（`v-\xe9`、`v-\xea`）与真实合法 UTF-8 标签（`v-\u{FFFD}`）指向**同一提交 OID** 时，
//!   `repo_list_tags` 必须返回明确不可写且互不碰撞的身份表示，阻止非 UTF-8 列表项直接构造合法单推请求误命中真实 `U+FFFD` 标签，
//!   同时保留真实 `U+FFFD` 标签的正常单推能力；
//! - `W4A-R5-P1-04`（P1）：
//!   `remote_set_url` 第 2 步 Push URL（重复值 `--unset-all` 与单值 `--replace-all`）注入 `ProcessRunnerPostSpawnFault::ExitUnconfirmed` 时，
//!   `exit_unconfirmed` 必须贯穿至最外层立即停止对同一 `.git/config` 的后续 Fetch 逆向补偿写入，并保留写入结果不确定及需人工核对的回执。

use super::*;
use crate::env_fix::{set_next_post_spawn_fault_for_test, ProcessRunnerPostSpawnFault};
use crate::ipc::{
    validate_prepare_tag_delete_remote_request, validate_tag_delete_local_request,
    validate_tag_delete_remote_request, validate_tag_name, validate_tag_push_request,
};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

/// 读取 `git remote get-url --all [--push]` 的原始字节行序列（只读探针）
fn read_effective_remote_url_bytes_r7(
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

/// 在独立临时目录创建指定引用后端（`reftable`）的工作仓库，确保跨文件系统支持原始非 UTF-8 引用字节
fn create_reftable_work_repo_r7(fx: &DualBareRemotesFixture, dir_name: &str) -> PathBuf {
    let repo = fx.root.path().join(dir_name);
    fs::create_dir_all(&repo).expect("create reftable work repo dir");
    fx.git_ok_in(
        &repo,
        &["init", "--template=", "--ref-format=reftable", "-b", "main"],
    );
    fx.configure_repo(&repo);
    assert_eq!(
        fx.git_readonly_stdout_in(&repo, &["rev-parse", "--show-ref-format"]),
        "reftable"
    );
    fs::write(repo.join("README.md"), b"r7 base\n").expect("write README.md");
    fx.git_ok_in(&repo, &["add", "README.md"]);
    fx.git_ok_in(&repo, &["commit", "-m", "feat: commit A"]);
    fs::write(repo.join("app.txt"), b"r7 v2\n").expect("write app.txt");
    fx.git_ok_in(&repo, &["add", "app.txt"]);
    fx.git_ok_in(&repo, &["commit", "-m", "feat: commit B"]);
    repo
}

/// 通过 `git update-ref --stdin` 向隔离仓库写入原始字节引用指令
fn run_git_update_ref_stdin_bytes_r7(
    fx: &DualBareRemotesFixture,
    repo_dir: &Path,
    stdin_bytes: &[u8],
) {
    let envs = fx.isolated_git_envs();
    let mut cmd =
        build_isolated_test_git_cmd(&fx.env_state, repo_dir, &["update-ref", "--stdin"], &envs);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn git update-ref --stdin");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin_bytes)
        .expect("write update-ref stdin bytes");
    let out = child.wait_with_output().expect("wait update-ref");
    assert!(
        out.status.success(),
        "git update-ref --stdin failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 按原始字节只读枚举仓库某前缀下的全部引用及直接对象 OID
fn read_raw_refs_oid_bytes_r7(
    fx: &DualBareRemotesFixture,
    repo_dir: &Path,
    prefix: &str,
) -> BTreeMap<Vec<u8>, String> {
    let mut envs = fx.isolated_git_envs();
    envs.push((OsString::from("GIT_OPTIONAL_LOCKS"), OsString::from("0")));
    let out = build_isolated_test_git_cmd(
        &fx.env_state,
        repo_dir,
        &[
            "--no-optional-locks",
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            prefix,
        ],
        &envs,
    )
    .output()
    .expect("run for-each-ref raw bytes");
    assert!(
        out.status.success(),
        "for-each-ref failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut map = BTreeMap::new();
    for raw_line in out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut cols = line.splitn(2, |&b| b == 0);
        if let (Some(ref_b), Some(oid_b)) = (cols.next(), cols.next()) {
            let oid = String::from_utf8_lossy(oid_b).trim().to_ascii_lowercase();
            map.insert(ref_b.to_vec(), oid);
        }
    }
    map
}

/// W4A-R5-P0-01（P0 残余收口）：
/// 1) 读写可见性差异：远端仅配置 `uploadpack.hideRefs=refs/heads/refs/tags/`（隐藏 `ls-remote` 但 `receive-pack` 仍可见），
///    单推与全推必须由批次启动前推送侧 `--dry-run --porcelain` 预检精准检出目标偏移至 `refs/heads/refs/tags/<name>` 并拒绝，
///    远端分支 OID 严格保持 `commit_a`、零标签写入；移除隐藏冲突分支后保留 `uploadpack.hideRefs` 正常推送成功；
/// 2) 批次间候选变化：紧缩命令行预算切分多批全推，在第 1 批完成后、第 2 批启动前向远端注入第 2 批首个标签对应的冲突分支
///    `refs/heads/refs/tags/<next_tag> -> commit_a`（并同时配置 `uploadpack.hideRefs` 隐藏之），
///    第 2 批启动前推送侧干跑预检必须拒绝第 2 批、保证冲突分支不被快进，并复用前批对账逻辑完整回报前批回执与未启动目标。
#[test]
fn r7_p0_01_tag_push_dry_run_catches_uploadpack_hide_refs_and_inter_batch_candidate_change() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r7-p0-01-dryrun");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "mirror2", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["push", "mirror2", "main"]);

    // 场景 1：仅在读取侧隐藏 `refs/heads/refs/tags/`（`uploadpack.hideRefs` 不影响 `receive-pack`！）
    fx.git_ok_in(
        &fx.bare_a,
        &[
            "config",
            "--add",
            "uploadpack.hideRefs",
            "refs/heads/refs/tags/",
        ],
    );
    fx.git_ok_in(
        &fx.bare_a,
        &["update-ref", "refs/heads/refs/tags/v-hidden", &commit_a],
    );
    fx.git_ok_in(
        &fx.bare_a,
        &["update-ref", "refs/heads/refs/tags/v-hidden-ann", &commit_a],
    );

    // 先验证只读 `git ls-remote` 确实看不到隐藏分支（证明单靠 ls-remote 会漏网）
    let ls_remote_hidden =
        fx.git_readonly_stdout_in(&fx.work_repo, &["ls-remote", "--", &bare_a_url, "refs/tags/v-hidden"]);
    assert!(
        ls_remote_hidden.is_empty(),
        "uploadpack.hideRefs must hide refs/heads/refs/tags/v-hidden from ls-remote, got: {ls_remote_hidden}"
    );

    // 本地创建指向 commit_b（可快进 commit_a）的轻量与附注标签，以及正常标签
    fx.git_ok_in(&fx.work_repo, &["tag", "v-hidden", &commit_b]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-hidden-ann", "-m", "annotated hidden", &commit_b],
    );
    let ann_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-hidden-ann"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-clean", &commit_b]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open repo");
        let repo_id = snap0.repo_id.clone();

        // 1a) 单推轻量标签 v-hidden -> 推送侧干跑预检必须拦截，远端隐藏分支保持 commit_a 且不创建标签
        let err_hidden_single = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-hidden".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-hidden".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r7-p0-01-hidden-single".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("pushing tag when uploadpack.hideRefs hides conflicting remote branch MUST be rejected by dry-run");
        assert_eq!(err_hidden_single.code, AppErrorCode::InvalidInput);
        let d_single = err_hidden_single.details.as_ref().expect("single details");
        assert_eq!(d_single["reason"], "ambiguous_remote_tag_push_target");
        assert_eq!(d_single["verificationSource"], "push_dry_run_porcelain");
        assert_eq!(d_single["autoRetryAllowed"], serde_json::json!(false));
        let conflicts = d_single["conflictingRemoteRefs"]
            .as_array()
            .expect("conflictingRemoteRefs");
        assert!(
            conflicts
                .iter()
                .any(|v| v == "refs/heads/refs/tags/v-hidden"),
            "conflictingRemoteRefs must report hidden remote branch: {conflicts:?}"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/heads/refs/tags/v-hidden"]),
            commit_a,
            "hidden remote branch MUST NOT be fast-forwarded"
        );
        assert!(
            !fx.git_readonly_in(&fx.bare_a, &["show-ref", "--verify", "refs/tags/v-hidden"])
                .status
                .success(),
            "refs/tags/v-hidden must not exist on remote"
        );

        // 1b) 全推（包含 v-hidden、v-hidden-ann、v-clean）-> 整批拒绝、零写入
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before hidden all")
            .state_version;
        let err_hidden_all = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![
                    TagPushExpectedRef {
                        tag_name: "v-clean".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-hidden".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-hidden-ann".to_string(),
                        object_oid: ann_oid.clone(),
                    },
                ],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r7-p0-01-hidden-all".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect_err("Push All with uploadpack-hidden conflicting remote branch MUST be rejected pre-write");
        assert_eq!(err_hidden_all.code, AppErrorCode::InvalidInput);
        let d_all = err_hidden_all.details.as_ref().expect("all details");
        assert_eq!(d_all["reason"], "ambiguous_remote_tag_push_target");
        assert_eq!(d_all["verificationSource"], "push_dry_run_porcelain");
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/heads/refs/tags/v-hidden"]),
            commit_a
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.bare_a,
                &["rev-parse", "refs/heads/refs/tags/v-hidden-ann"]
            ),
            commit_a
        );
        assert!(
            !fx.git_readonly_in(&fx.bare_a, &["show-ref", "--verify", "refs/tags/v-clean"])
                .status
                .success(),
            "v-clean must not be written when batch dry-run rejects"
        );

        // 1c) 正向边界：删除隐藏冲突分支后，保留 uploadpack.hideRefs，单推 v-hidden 正常成功
        fx.git_ok_in(
            &fx.bare_a,
            &["update-ref", "-d", "refs/heads/refs/tags/v-hidden"],
        );
        fx.git_ok_in(
            &fx.bare_a,
            &["update-ref", "-d", "refs/heads/refs/tags/v-hidden-ann"],
        );
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before positive single")
            .state_version;
        let ok_resp = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-hidden".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-hidden".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r7-p0-01-hidden-cleared-ok".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect("single push must succeed once hidden conflicting remote branch is removed");
        assert!(ok_resp.all_succeeded);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-hidden"]),
            commit_b
        );

        // 场景 2：多批次全推中，第 1 批完成后、第 2 批启动前远端新增第 2 批标签对应的冲突分支
        // 清理临时标签并准备 12 个确定性分批标签（与 r3 相同紧缩预算 1_700）
        for old_tag in ["v-hidden", "v-hidden-ann", "v-clean"] {
            fx.git_ok_in(&fx.work_repo, &["tag", "-d", old_tag]);
        }
        let mut expected_12 = Vec::with_capacity(12);
        let mut all_names_12 = Vec::with_capacity(12);
        for i in 0..12 {
            let name = format!("v-r7batch-{i:02}");
            fx.git_ok_in(&fx.work_repo, &["tag", &name, &commit_b]);
            all_names_12.push(name.clone());
            expected_12.push(TagPushExpectedRef {
                tag_name: name,
                object_oid: commit_b.clone(),
            });
        }
        // 同时给 bare_b 配上 uploadpack.hideRefs，确保第 2 批拦截纯靠推送侧干跑预检
        fx.git_ok_in(
            &fx.bare_b,
            &[
                "config",
                "--add",
                "uploadpack.hideRefs",
                "refs/heads/refs/tags/",
            ],
        );

        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before batched push")
            .state_version;

        let injected_tag_slot: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
        let injected_tag_for_hook = Arc::clone(&injected_tag_slot);
        let bare_b_for_hook = fx.bare_b.clone();
        let env_state_for_hook = fx.env_state.clone();
        let envs_for_hook = fx.isolated_git_envs();
        let commit_a_for_hook = commit_a.clone();
        let names_for_hook = all_names_12.clone();

        let batch2_err = tag_push_for_session_with_hooks(
            &handle,
            &session,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "mirror2".to_string(),
                expected_push_url: bare_b_url.clone(),
                mode: TagPushMode::All,
                expected_tags: expected_12,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r7-p0-01-inter-batch-conflict".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                command_line_budget_override: Some(1_700),
                after_first_batch_before_second: Some(Box::new(move || {
                    // 找出尚未推送至 bare_b 的首个标签（即第 2 批首项），并在 bare_b 上注入可被快进的同名远端分支
                    let out = build_isolated_test_git_cmd(
                        &env_state_for_hook,
                        &bare_b_for_hook,
                        &["for-each-ref", "--format=%(refname)", "refs/tags"],
                        &envs_for_hook,
                    )
                    .output()
                    .expect("list bare_b tags after batch 1");
                    assert!(out.status.success());
                    let pushed_text = String::from_utf8_lossy(&out.stdout);
                    let next_tag = names_for_hook
                        .iter()
                        .find(|name| {
                            let full = format!("refs/tags/{name}");
                            !pushed_text.lines().any(|line| line.trim() == full)
                        })
                        .expect("must have at least one unpushed tag for batch 2")
                        .clone();
                    let conflict_branch = format!("refs/heads/refs/tags/{next_tag}");
                    let upd = build_isolated_test_git_cmd(
                        &env_state_for_hook,
                        &bare_b_for_hook,
                        &["update-ref", &conflict_branch, &commit_a_for_hook],
                        &envs_for_hook,
                    )
                    .output()
                    .expect("inject conflict branch between batches");
                    assert!(upd.status.success());
                    *injected_tag_for_hook
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(next_tag);
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("inter-batch conflict branch injection MUST reject batch 2 and reconcile batch 1");

        let injected_tag = injected_tag_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .expect("hook must have injected a batch-2 conflict branch");
        let conflict_branch = format!("refs/heads/refs/tags/{injected_tag}");
        let conflict_tag_ref = format!("refs/tags/{injected_tag}");

        assert_eq!(batch2_err.code, AppErrorCode::InvalidInput);
        assert!(!batch2_err.retryable);
        let d_b2 = batch2_err.details.as_ref().expect("batch2 details");
        assert_eq!(d_b2["reason"], "ambiguous_remote_tag_push_target");
        assert_eq!(d_b2["verificationSource"], "push_dry_run_porcelain");
        assert_eq!(
            d_b2["clientProcessState"],
            "prior_batches_completed_next_not_started"
        );
        assert_eq!(d_b2["processSpawned"], serde_json::json!(true));
        assert_eq!(d_b2["remoteWritePossible"], serde_json::json!(true));
        assert_eq!(d_b2["autoRetryAllowed"], serde_json::json!(false));
        assert_eq!(d_b2["remoteProbeSucceeded"], serde_json::json!(true));

        let partial_refs = d_b2["partialRefResults"]
            .as_array()
            .expect("partialRefResults from batch 1");
        assert!(
            !partial_refs.is_empty() && partial_refs.len() < 12,
            "batch 1 results must be preserved while later batches stopped (got {})",
            partial_refs.len()
        );
        let recon = d_b2["reconciledRemoteTargets"]
            .as_array()
            .expect("reconciledRemoteTargets");
        assert_eq!(recon.len(), 12);
        assert!(recon
            .iter()
            .any(|t| t["outcomeStatus"] == "observed_present_matching_expected_oid"));
        assert!(recon.iter().any(|t| {
            t["remoteRef"] == conflict_tag_ref && t["outcomeStatus"] == "not_started"
        }));

        // 磁盘真值：第 2 批冲突分支仍严格指向 commit_a（绝未被快进），且第 2 批标签未创建
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_b, &["rev-parse", &conflict_branch]),
            commit_a,
            "inter-batch conflicting remote branch MUST remain at commit_a"
        );
        assert!(
            !fx.git_readonly_in(&fx.bare_b, &["show-ref", "--verify", &conflict_tag_ref])
                .status
                .success(),
            "batch 2 tag must not be created after dry-run rejection"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R5-P1-02（P1 残余收口）：
/// 非 UTF-8 标签 `v-\xe9`（`76 2D E9`）、`v-\xea`（`76 2D EA`）与真实合法 UTF-8 标签 `v-\u{FFFD}`（`76 2D EF BF BD`）
/// **同时指向同一提交 `commit_a`** 时：
/// 1) `repo_list_tags` 必须为非 UTF-8 标签返回明确不可写且单射无碰撞的身份（`[non-utf8:v-\xe9]`、`[non-utf8:v-\xea]`），
///    同时保留真实 `U+FFFD` 标签的原名 `v-\u{FFFD}`；
/// 2) 从非 UTF-8 列表项构造的单推、本地删、远端删准备与远端删请求全部被双端校验直接拒绝，
///    绝不命中同 OID 的真实 `v-\u{FFFD}` 标签（远端保持零写入）；
/// 3) 从真实 `v-\u{FFFD}` 列表项构造的单推请求正常通过校验并精确推送 `76 2D EF BF BD -> commit_a` 至远端。
#[test]
fn r7_p1_02_non_utf8_and_genuine_fffd_tags_same_oid_list_to_single_push_disambiguated() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r7-p1-02-same-oid");
    let work = create_reftable_work_repo_r7(&fx, "work-r7-same-oid");
    let bare_a_url = fx.bare_a_url();
    let commit_a = fx.git_readonly_stdout_in(&work, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&work, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&work, &["push", "origin", "main"]);

    // 三个标签全部指向同一个 commit_a！
    let mut stdin_cmds = Vec::new();
    stdin_cmds.extend_from_slice(b"create refs/tags/v-\xe9 ");
    stdin_cmds.extend_from_slice(commit_a.as_bytes());
    stdin_cmds.push(b'\n');
    stdin_cmds.extend_from_slice(b"create refs/tags/v-\xea ");
    stdin_cmds.extend_from_slice(commit_a.as_bytes());
    stdin_cmds.push(b'\n');
    stdin_cmds.extend_from_slice(b"create refs/tags/v-\xef\xbf\xbd ");
    stdin_cmds.extend_from_slice(commit_a.as_bytes());
    stdin_cmds.push(b'\n');
    run_git_update_ref_stdin_bytes_r7(&fx, &work, &stdin_cmds);

    let fffd_full_ref_bytes = b"refs/tags/v-\xef\xbf\xbd".to_vec();
    let non_utf8_e9_bytes = b"refs/tags/v-\xe9".to_vec();
    let non_utf8_ea_bytes = b"refs/tags/v-\xea".to_vec();

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&work).await.expect("open reftable repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 列表读取：三条标签同指 commit_a，但公开身份必须彻底分离且非 UTF-8 项明确不可写
        let list_resp = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
        )
        .await
        .expect("repo_list_tags must succeed");
        assert_eq!(list_resp.tags.len(), 3);
        assert!(list_resp.tags.iter().all(|t| t.object_oid == commit_a));

        let entry_e9 = list_resp
            .tags
            .iter()
            .find(|t| t.name == "[non-utf8:v-\\xe9]")
            .expect("non-utf8 v-\\xe9 must have explicit unwritable escaped identity");
        assert_eq!(entry_e9.full_name, "refs/tags/[non-utf8:v-\\xe9]");

        let entry_ea = list_resp
            .tags
            .iter()
            .find(|t| t.name == "[non-utf8:v-\\xea]")
            .expect("distinct non-utf8 v-\\xea must not collide with v-\\xe9");
        assert_eq!(entry_ea.full_name, "refs/tags/[non-utf8:v-\\xea]");

        let entry_fffd = list_resp
            .tags
            .iter()
            .find(|t| t.name == "v-\u{FFFD}")
            .expect("genuine UTF-8 U+FFFD tag must retain its exact name");
        assert_eq!(entry_fffd.full_name, "refs/tags/v-\u{FFFD}");

        // 校验器层面确认不可写 vs 正常可写
        assert!(validate_tag_name("name", &entry_e9.name).is_err());
        assert!(validate_tag_name("name", &entry_ea.name).is_err());
        assert!(validate_tag_name("name", &entry_fffd.name).is_ok());

        // 2. 直接从非 UTF-8 列表项构造单推请求 -> 必须被校验器与写入口双重拒绝，绝不误推同 OID 的真实 U+FFFD 标签
        let bad_push_req = TagPushRequest {
            repo_id: repo_id.clone(),
            remote_name: "origin".to_string(),
            expected_push_url: bare_a_url.clone(),
            mode: TagPushMode::Single {
                tag_name: entry_e9.name.clone(),
            },
            expected_tags: vec![TagPushExpectedRef {
                tag_name: entry_e9.name.clone(),
                object_oid: entry_e9.object_oid.clone(),
            }],
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: "op-r7-p1-02-nonutf8-from-list".to_string(),
            expected_state_version: list_resp.state_version,
        };
        assert!(
            validate_tag_push_request(&bad_push_req).is_err(),
            "non-UTF-8 list entry name MUST NOT produce a valid TagPushRequest"
        );
        let err_push =
            commands::repo_tag_push_with_sink_in_state(&state, bad_push_req.clone(), |_| {})
                .await
                .expect_err("single push constructed from non-UTF-8 list entry MUST fail at command gate");
        assert_eq!(err_push.code, AppErrorCode::InvalidInput);
        // 直接调用底层 cli_writer::tag_push 同样拒绝并携带明确的 non_utf8_tag_name_not_supported 详情
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let err_push_direct = tag_push(&handle, bad_push_req, |_| {})
            .await
            .expect_err("direct cli_writer::tag_push with non-UTF-8 list identity MUST fail");
        assert_eq!(err_push_direct.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_push_direct
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("non_utf8_tag_name_not_supported")
        );
        assert!(
            read_raw_refs_oid_bytes_r7(&fx, &fx.bare_a, "refs/tags").is_empty(),
            "remote MUST have zero tags after rejecting non-UTF-8 list entry push (never hit same-OID genuine U+FFFD tag)"
        );

        // 同时确认非 UTF-8 列表项也无法构造合法的本地删除、远端删除准备与远端删除请求
        assert!(validate_tag_delete_local_request(&TagDeleteLocalRequest {
            repo_id: repo_id.clone(),
            name: entry_e9.name.clone(),
            expected_object_oid: entry_e9.object_oid.clone(),
            operation_id: "op-r7-p1-02-del-local".to_string(),
            expected_state_version: list_resp.state_version,
        })
        .is_err());
        assert!(validate_prepare_tag_delete_remote_request(&PrepareTagDeleteRemoteRequest {
            repo_id: repo_id.clone(),
            remote_name: "origin".to_string(),
            tag_name: entry_e9.name.clone(),
            operation_id: "op-r7-p1-02-prep-del-remote".to_string(),
            auth_mode: SyncAuthMode::NonInteractive,
        })
        .is_err());
        assert!(validate_tag_delete_remote_request(&TagDeleteRemoteRequest {
            repo_id: repo_id.clone(),
            remote_name: "origin".to_string(),
            expected_push_url: bare_a_url.clone(),
            tag_name: entry_e9.name.clone(),
            expected_remote_object_oid: entry_e9.object_oid.clone(),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: "op-r7-p1-02-del-remote".to_string(),
            expected_state_version: list_resp.state_version,
        })
        .is_err());

        // 3. 直接从真实 U+FFFD 列表项构造单推请求 -> 正常放行并精确推送 76 2D EF BF BD -> commit_a
        let genuine_push_req = TagPushRequest {
            repo_id: repo_id.clone(),
            remote_name: "origin".to_string(),
            expected_push_url: bare_a_url.clone(),
            mode: TagPushMode::Single {
                tag_name: entry_fffd.name.clone(),
            },
            expected_tags: vec![TagPushExpectedRef {
                tag_name: entry_fffd.name.clone(),
                object_oid: entry_fffd.object_oid.clone(),
            }],
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: "op-r7-p1-02-genuine-fffd-from-list".to_string(),
            expected_state_version: list_resp.state_version,
        };
        assert!(validate_tag_push_request(&genuine_push_req).is_ok());
        let ok_resp = commands::repo_tag_push_with_sink_in_state(&state, genuine_push_req, |_| {})
            .await
            .expect("genuine U+FFFD list entry MUST remain pushable");
        assert!(ok_resp.all_succeeded);

        let remote_tags = read_raw_refs_oid_bytes_r7(&fx, &fx.bare_a, "refs/tags");
        assert_eq!(remote_tags.len(), 1);
        assert_eq!(remote_tags.get(&fffd_full_ref_bytes), Some(&commit_a));
        assert!(!remote_tags.contains_key(&non_utf8_e9_bytes));
        assert!(!remote_tags.contains_key(&non_utf8_ea_bytes));

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R5-P1-04（P1 残余收口）：
/// 复用 `r6_remotes_fixes` 第 2 步故障注入夹具，在双步编辑（第 1 步修改 Fetch URL，第 2 步修改重复 Push URL `--unset-all`
/// 及单值 Push URL `--replace-all`）的第 2 步注入 `ProcessRunnerPostSpawnFault::ExitUnconfirmed`：
/// 1) `exit_unconfirmed` 必须贯穿 `ReplaceSlotError` 至最外层 `remote_set_url_internal`；
/// 2) 一旦命中立即停止对该 `.git/config` 的一切后续补偿写入：绝不启动 Fetch URL 逆向写入（`before_compensation_spawn` 从未调用，
///    且磁盘上 Fetch URL 保持第 1 步已写入的值而非回写旧值）；
/// 3) 返回的错误回执必须明确保留 `exitUnconfirmed=true`、`writeOutcomeUncertain=true`、`autoRetryAllowed=false`、
///    `rollbackAttempted=false`、`rollbackSucceeded=false`、`partialWrite=true`、`rollbackSkippedReason="exit_unconfirmed"` 与人工核对文案。
#[test]
fn r7_p1_04_exit_unconfirmed_in_step2_stops_outer_fetch_rollback_and_preserves_uncertain_receipt() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r7-p1-04-exit-unconf");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    // 场景 1：单值 Fetch [bare_b_url] + 重复 Push URL [bare_a_url, bare_a_url]（第 2 步触发 `--unset-all` 重建）
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_b_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.origin.pushurl",
            &bare_a_url,
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.origin.pushurl",
            &bare_a_url,
        ],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open repo");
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
        .expect("list1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin1");
        let fetch_id1 = origin1.fetch_url_entries[0].entry_id.clone();
        let first_push_id1 = origin1.push_url_entries[0].entry_id.clone();

        let step1_new_fetch = "https://fetch-step1-exit-unconfirmed.example/r.git".to_string();
        let fault_cwd_1 = handle.worktree_root().to_path_buf();
        let comp_invoked_1 = Arc::new(AtomicBool::new(false));
        let comp_invoked_1_hook = Arc::clone(&comp_invoked_1);

        let err_dup = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(step1_new_fetch.clone()),
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_b_url.clone()),
                expected_push_url: Some(bare_a_url.clone()),
                target_fetch_url_entry_id: Some(fetch_id1),
                target_push_url_entry_id: Some(first_push_id1),
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r7-p1-04-dup-push-exit-unconfirmed".to_string(),
                expected_state_version: list1.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &fault_cwd_1,
                        Some(ProcessRunnerPostSpawnFault::ExitUnconfirmed(
                            "simulated step2 duplicate push --unset-all exit unconfirmed"
                                .to_string(),
                        )),
                    );
                })),
                before_compensation_spawn: Some(Box::new(move || {
                    comp_invoked_1_hook.store(true, Ordering::SeqCst);
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("ExitUnconfirmed on step2 duplicate push --unset-all MUST fail without running outer Fetch rollback");
        // 确保测试故障表无残留
        set_next_post_spawn_fault_for_test(handle.worktree_root(), None);

        assert!(!err_dup.retryable);
        assert!(
            !comp_invoked_1.load(Ordering::SeqCst),
            "outer compensation MUST NOT be invoked when step2 hit ExitUnconfirmed"
        );
        let d1 = err_dup.details.as_ref().expect("dup exit_unconfirmed details");
        assert_eq!(d1["exitUnconfirmed"], serde_json::json!(true));
        assert_eq!(d1["processSpawned"], serde_json::json!(true));
        assert_eq!(d1["writeOutcomeUncertain"], serde_json::json!(true));
        assert_eq!(d1["autoRetryAllowed"], serde_json::json!(false));
        assert_eq!(d1["rollbackAttempted"], serde_json::json!(false));
        assert_eq!(d1["rollbackSucceeded"], serde_json::json!(false));
        assert_eq!(d1["partialWrite"], serde_json::json!(true));
        assert_eq!(d1["rollbackSkippedReason"], "exit_unconfirmed");
        assert!(
            err_dup.message.contains("退出未确认") && err_dup.message.contains("人工核对"),
            "error message must clearly report unconfirmed exit and manual verification: {}",
            err_dup.message
        );
        // 关键磁盘真值：第 1 步已写入的 Fetch URL 未被逆向写回 bare_b_url（证明绝未启动后续 Fetch 逆写！）
        assert_eq!(
            read_effective_remote_url_bytes_r7(&fx, &fx.work_repo, "origin", false),
            vec![step1_new_fetch.as_bytes().to_vec()],
            "step-1 Fetch URL MUST remain untouched (no Fetch rollback write started after ExitUnconfirmed)"
        );

        // 场景 2：单值 Fetch [bare_b_url] + 单值 Push URL [bare_a_url]（第 2 步走 `--replace-all`）同样传播 `ExitUnconfirmed` 并停止 Fetch 逆写
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--replace-all",
                "remote.origin.url",
                &bare_b_url,
            ],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--replace-all",
                "remote.origin.pushurl",
                &bare_a_url,
            ],
        );
        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin2");
        let fetch_id2 = origin2.fetch_url_entries[0].entry_id.clone();
        let push_id2 = origin2.push_url_entries[0].entry_id.clone();

        let step1_new_fetch_2 = "https://fetch-step1-single-push-unconf.example/r.git".to_string();
        let fault_cwd_2 = handle.worktree_root().to_path_buf();
        let comp_invoked_2 = Arc::new(AtomicBool::new(false));
        let comp_invoked_2_hook = Arc::clone(&comp_invoked_2);

        let err_single = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(step1_new_fetch_2.clone()),
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_b_url.clone()),
                expected_push_url: Some(bare_a_url.clone()),
                target_fetch_url_entry_id: Some(fetch_id2),
                target_push_url_entry_id: Some(push_id2),
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r7-p1-04-single-push-exit-unconfirmed".to_string(),
                expected_state_version: list2.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &fault_cwd_2,
                        Some(ProcessRunnerPostSpawnFault::ExitUnconfirmed(
                            "simulated step2 single push --replace-all exit unconfirmed".to_string(),
                        )),
                    );
                })),
                before_compensation_spawn: Some(Box::new(move || {
                    comp_invoked_2_hook.store(true, Ordering::SeqCst);
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("ExitUnconfirmed on step2 single push --replace-all MUST stop Fetch rollback");
        set_next_post_spawn_fault_for_test(handle.worktree_root(), None);

        assert!(!err_single.retryable);
        assert!(!comp_invoked_2.load(Ordering::SeqCst));
        let d2 = err_single
            .details
            .as_ref()
            .expect("single exit_unconfirmed details");
        assert_eq!(d2["exitUnconfirmed"], serde_json::json!(true));
        assert_eq!(d2["writeOutcomeUncertain"], serde_json::json!(true));
        assert_eq!(d2["autoRetryAllowed"], serde_json::json!(false));
        assert_eq!(d2["rollbackAttempted"], serde_json::json!(false));
        assert_eq!(d2["rollbackSucceeded"], serde_json::json!(false));
        assert_eq!(d2["partialWrite"], serde_json::json!(true));
        assert_eq!(d2["rollbackSkippedReason"], "exit_unconfirmed");
        assert_eq!(
            read_effective_remote_url_bytes_r7(&fx, &fx.work_repo, "origin", false),
            vec![step1_new_fetch_2.as_bytes().to_vec()],
            "step-1 Fetch URL MUST remain untouched after single-push ExitUnconfirmed"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}
