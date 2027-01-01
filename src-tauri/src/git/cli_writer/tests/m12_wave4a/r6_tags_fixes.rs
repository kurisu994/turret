//! M1.2 Wave 4A 第 6 轮（Tags 方向：2 P0 + 3 P1）确定性回归测试套件：
//! - `W4A-R4-P0-01`（含 `W4A-R2-P1-02` 残余）：`files` 与 `reftable` 双引用后端下带 `U+00A0`（NBSP）尾缀的精确与通配 fetch refspec 原样保留，拦截跨作用域符号追踪引用删除本地标签与其他远端映射冲突；
//! - `W4A-R5-P0-01`：单推与全推标签时若远端存在 `refs/heads/refs/tags/<name>`、`refs/remotes/refs/tags/<name>`、`refs/tags/refs/tags/<name>`、`refs/remotes/refs/tags/<name>/HEAD` 或弱匹配候选引用，写前明确拒绝且远端分支 OID 逐字节不变；
//! - `W4A-R5-P1-02`：非 UTF-8 原始字节标签名（如尾字节 `0xE9`）单推/全推写前明确拒绝，与真实 `U+FFFD` 标签名并存时真实 `U+FFFD` 标签按原始字节无损精准推送；
//! - `W4A-R5-P1-03`：`repo_list_remotes` 与 `repo_list_tags` 移除无条件 `handle.refresh_snapshot(None)`，在真实 `blob:none` 部分克隆 + 暂存重命名诱饵下零 promisor 拉取且 `.git/objects` 逐字节不变，并验证 Git 2.40–2.44 离线拒绝对象内容探测；
//! - `W4A-R5-P1-06`：`repo_prepare_tag_delete_remote` 在最终异步核验等待窗口中发生取消、关仓重开同一物理目录或并发写推进版本时，交付前同步复核准确拦截。

use super::*;
use crate::git::cli_writer::branch_remote_refspec::{
    extract_normalized_positive_fetch_dst, normalize_exact_fetch_refspec_dst,
    normalize_fetch_refspec_dst, NormalizedFetchDst,
};
use crate::git::cli_writer::sync_force_push_tracking::map_fetch_refspec_to_local_tracking_ref;
use crate::git::reader::{list_tags_for_session_with_hooks, TagListTestHooks};
use crate::repo_manager::sha256_hex;
use std::collections::BTreeMap;
use std::io::Write;
use std::process::Stdio;
use std::sync::{Arc, Barrier};

/// 递归采集目录内全部常规文件的 `(相对路径, 字节长度, SHA-256)` 确定性快照（用于验证本地 ODB 零新增/零改动）
fn snapshot_dir_tree_digest_r6(root: &Path) -> BTreeMap<String, (u64, String)> {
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

/// 纯本地离线判定指定对象 OID 是否存在于仓库 `.git/objects`（全版本 Git >= 2.40 兼容且绝不触发 promisor 懒加载）
fn local_odb_contains_oid_offline_r6(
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
            "offline verify-pack failed: {}",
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

/// 在独立临时目录创建指定引用后端（`files` 或 `reftable`）的真实工作仓库
fn create_work_repo_with_ref_format(
    fx: &DualBareRemotesFixture,
    dir_name: &str,
    ref_format: &str,
) -> PathBuf {
    let repo = fx.root.path().join(dir_name);
    fs::create_dir_all(&repo).expect("create work repo dir");
    let format_flag = format!("--ref-format={ref_format}");
    fx.git_ok_in(
        &repo,
        &["init", "--template=", &format_flag, "-b", "main"],
    );
    fx.configure_repo(&repo);
    assert_eq!(
        fx.git_readonly_stdout_in(&repo, &["rev-parse", "--show-ref-format"]),
        ref_format
    );
    fs::write(repo.join("README.md"), b"r6 base\n").expect("write README.md");
    fx.git_ok_in(&repo, &["add", "README.md"]);
    fx.git_ok_in(&repo, &["commit", "-m", "feat: commit A"]);
    fs::write(repo.join("app.txt"), b"r6 v2\n").expect("write app.txt");
    fx.git_ok_in(&repo, &["add", "app.txt"]);
    fx.git_ok_in(&repo, &["commit", "-m", "feat: commit B"]);
    repo
}

/// 通过 `git update-ref --stdin` 向隔离仓库写入原始字节引用指令（支持 `reftable` 后端非 UTF-8 原始字节引用名）
fn run_git_update_ref_stdin_bytes(fx: &DualBareRemotesFixture, repo_dir: &Path, stdin_bytes: &[u8]) {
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
        .expect("write update-ref stdin");
    let out = child.wait_with_output().expect("wait update-ref");
    assert!(
        out.status.success(),
        "git update-ref --stdin failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 只读采集 `git for-each-ref --format=%(refname)%00%(objectname)` 原始字节映射（绝不经 `from_utf8_lossy`）
fn read_raw_refs_oid_bytes(
    fx: &DualBareRemotesFixture,
    repo_dir: &Path,
    prefix: &str,
) -> BTreeMap<Vec<u8>, String> {
    let out = fx.git_readonly_in(
        repo_dir,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            prefix,
        ],
    );
    assert!(
        out.status.success(),
        "git for-each-ref failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut map = BTreeMap::new();
    for raw_line in out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let Some(sep) = line.iter().position(|&b| b == 0) else {
            continue;
        };
        let ref_bytes = line[..sep].to_vec();
        let oid = String::from_utf8_lossy(&line[sep + 1..])
            .trim()
            .to_ascii_lowercase();
        map.insert(ref_bytes, oid);
    }
    map
}

/// W4A-R4-P0-01（含 W4A-R2-P1-02 残余）：
/// 1) 单元核验 `parse_remote_fetch_refspecs_from_config_null`、精确/通配规范化及强推/标签映射函数全部保留尾部 `U+00A0`（NBSP）；
/// 2) 分别在真实 `files` 与 `reftable` 双引用后端仓库中验证：
///    - 精确映射 `refs/tags/v1:refs/remotes/origin/tags/v1<NBSP>` 指向本地保护标签 `refs/tags/keep`（且无尾缀 `v1` 不存在）时，远端标签删除与推送均被拒绝，本地 `keep` 与远端 `v1` 均完好；
///    - 通配映射 `+refs/tags/*:refs/remotes/origin/tags/*<NBSP>` 指向本地保护标签 `refs/tags/keep` 时，远端标签删除被拒绝，本地 `keep` 与远端 `v2` 均完好；
///    - 其他远端配置带 `<NBSP>` 尾缀的重叠映射时，跨远端独占校验精准捕获并拒绝。
#[test]
fn r6_p0_01_unicode_nbsp_refspec_exact_and_glob_blocks_cross_scope_delete_files_and_reftable() {
    let nbsp = "\u{00A0}";
    let exact_dst = format!("refs/remotes/origin/tags/v1{nbsp}");
    let exact_spec = format!("refs/tags/v1:{exact_dst}");
    let glob_dst = format!("refs/remotes/origin/tags/*{nbsp}");
    let glob_spec = format!("+refs/tags/*:{glob_dst}");

    // 1. 纯函数级验证：所有 refspec 解析与规范化函数严禁裁掉 U+00A0
    let raw_null = format!("remote.origin.fetch\n{exact_spec}\0remote.origin.fetch\n{glob_spec}\0");
    let parsed = parse_remote_fetch_refspecs_from_config_null(raw_null.as_bytes());
    assert_eq!(
        parsed.get("origin").cloned().unwrap_or_default(),
        vec![exact_spec.clone(), glob_spec.clone()],
        "parse_remote_fetch_refspecs_from_config_null must preserve trailing U+00A0"
    );
    assert_eq!(normalize_exact_fetch_refspec_dst(&exact_dst), exact_dst);
    assert_eq!(
        normalize_exact_fetch_refspec_dst(&format!("remotes/origin/tags/v1{nbsp}")),
        exact_dst
    );
    assert_eq!(
        normalize_fetch_refspec_dst("refs/tags/v1", &exact_dst),
        exact_dst
    );
    assert_eq!(
        normalize_fetch_refspec_dst("refs/tags/*", &glob_dst),
        glob_dst
    );
    assert_eq!(
        extract_normalized_positive_fetch_dst(&exact_spec),
        Some(NormalizedFetchDst::Exact(exact_dst.clone()))
    );
    assert_eq!(
        extract_normalized_positive_fetch_dst(&glob_spec),
        Some(NormalizedFetchDst::Glob(glob_dst.clone()))
    );
    assert_eq!(
        map_fetch_refspec_to_local_tracking_ref_for_tag(&exact_spec, "refs/tags/v1")
            .expect("exact nbsp mapping"),
        Some(exact_dst.clone())
    );
    assert_eq!(
        map_fetch_refspec_to_local_tracking_ref_for_tag(&glob_spec, "refs/tags/v2")
            .expect("glob nbsp mapping"),
        Some(format!("refs/remotes/origin/tags/v2{nbsp}"))
    );
    assert_eq!(
        map_fetch_refspec_to_local_tracking_ref(
            &format!("+refs/heads/main:refs/remotes/origin/main{nbsp}"),
            "refs/heads/main"
        )
        .expect("force-push nbsp mapping"),
        Some(format!("refs/remotes/origin/main{nbsp}"))
    );

    // 2. 真实 files 与 reftable 双后端端到端回归
    let rt = build_wave4a_rt();
    for ref_format in ["files", "reftable"] {
        let fx = DualBareRemotesFixture::new(&format!("turret-w4a-r6-p0-01-{ref_format}"));
        let work = create_work_repo_with_ref_format(&fx, &format!("work-{ref_format}"), ref_format);
        let bare_a_url = fx.bare_a_url();
        let bare_b_url = fx.bare_b_url();
        let commit_b = fx.git_readonly_stdout_in(&work, &["rev-parse", "HEAD"]);
        let commit_a = fx.git_readonly_stdout_in(&work, &["rev-parse", "HEAD~1"]);

        fx.git_ok_in(&work, &["remote", "add", "origin", &bare_a_url]);
        fx.git_ok_in(&work, &["remote", "add", "other", &bare_b_url]);
        fx.git_ok_in(&work, &["push", "origin", "main"]);
        fx.git_ok_in(&work, &["tag", "v1", &commit_b]);
        fx.git_ok_in(&work, &["tag", "v2", &commit_b]);
        fx.git_ok_in(&work, &["tag", "v3", &commit_b]);
        fx.git_ok_in(&work, &["tag", "keep", &commit_a]);
        fx.git_ok_in(
            &work,
            &["push", "origin", "refs/tags/v1", "refs/tags/v2", "refs/tags/v3"],
        );

        // 配置精确映射与通配映射均带尾部 U+00A0（NBSP），且无尾缀的 tracking 引用均不存在
        fx.git_ok_in(
            &work,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.fetch",
                &exact_spec,
            ],
        );
        fx.git_ok_in(
            &work,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.fetch",
                &glob_spec,
            ],
        );

        // 精确映射目标指向 refs/tags/keep；通配映射目标 v2<NBSP> 指向 refs/tags/keep
        let tracking_v1_nbsp = format!("refs/remotes/origin/tags/v1{nbsp}");
        let tracking_v2_nbsp = format!("refs/remotes/origin/tags/v2{nbsp}");
        fx.git_ok_in(&work, &["symbolic-ref", &tracking_v1_nbsp, "refs/tags/keep"]);
        fx.git_ok_in(&work, &["symbolic-ref", &tracking_v2_nbsp, "refs/tags/keep"]);

        // 确认无尾缀的 refs/remotes/origin/tags/v1 与 v2 均不存在（精准复现 r5 报告中的绕过条件）
        assert!(!fx
            .git_readonly_in(&work, &["show-ref", "--verify", "refs/remotes/origin/tags/v1"])
            .status
            .success());
        assert!(!fx
            .git_readonly_in(&work, &["show-ref", "--verify", "refs/remotes/origin/tags/v2"])
            .status
            .success());

        // 另一远端 other 配置了与 origin v3<NBSP> 重叠的通配映射
        fx.git_ok_in(
            &work,
            &[
                "config",
                "--local",
                "--add",
                "remote.other.fetch",
                &format!("+refs/tags/v3:refs/remotes/origin/tags/v3{nbsp}"),
            ],
        );

        rt.block_on(async {
            let state = fx.create_app_state();
            let snap = state.open_repo(&work).await.expect("open repo");
            let repo_id = snap.repo_id.clone();

            // 2a) 精确映射带 NBSP 尾缀的 tracking 符号引用 -> 远端删除 v1 必须写前拒绝
            let err_exact_del = commands::repo_tag_delete_remote_with_sink_in_state(
                &state,
                TagDeleteRemoteRequest {
                    repo_id: repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: bare_a_url.clone(),
                    tag_name: "v1".to_string(),
                    expected_remote_object_oid: commit_b.clone(),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: format!("op-r6-p0-01-{ref_format}-exact-del"),
                    expected_state_version: snap.state_version,
                },
                |_| {},
            )
            .await
            .expect_err("exact NBSP tracking symref to refs/tags/keep must be rejected");
            assert_eq!(err_exact_del.code, AppErrorCode::InvalidInput);
            assert_eq!(
                err_exact_del
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("unsafe_remote_tag_tracking_symref")
            );
            assert_eq!(
                fx.git_readonly_stdout_in(&work, &["rev-parse", "refs/tags/keep"]),
                commit_a,
                "[{ref_format}] local refs/tags/keep MUST survive exact NBSP rejection"
            );
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v1"]),
                commit_b,
                "[{ref_format}] remote refs/tags/v1 MUST remain untouched"
            );

            // 2b) 精确映射带 NBSP 尾缀 -> 推送 v1 同样必须写前拒绝
            let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("snap before exact push")
                .state_version;
            let err_exact_push = commands::repo_tag_push_with_sink_in_state(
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
                    operation_id: format!("op-r6-p0-01-{ref_format}-exact-push"),
                    expected_state_version: cur_v,
                },
                |_| {},
            )
            .await
            .expect_err("exact NBSP tracking symref must also reject tag_push");
            assert_eq!(err_exact_push.code, AppErrorCode::InvalidInput);

            // 2c) 通配映射带 NBSP 尾缀的 tracking 符号引用 -> 远端删除 v2 必须写前拒绝
            let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("snap before glob del")
                .state_version;
            let err_glob_del = commands::repo_tag_delete_remote_with_sink_in_state(
                &state,
                TagDeleteRemoteRequest {
                    repo_id: repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: bare_a_url.clone(),
                    tag_name: "v2".to_string(),
                    expected_remote_object_oid: commit_b.clone(),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: format!("op-r6-p0-01-{ref_format}-glob-del"),
                    expected_state_version: cur_v,
                },
                |_| {},
            )
            .await
            .expect_err("glob NBSP tracking symref to refs/tags/keep must be rejected");
            assert_eq!(err_glob_del.code, AppErrorCode::InvalidInput);
            assert_eq!(
                err_glob_del
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("unsafe_remote_tag_tracking_symref")
            );
            assert_eq!(
                fx.git_readonly_stdout_in(&work, &["rev-parse", "refs/tags/keep"]),
                commit_a,
                "[{ref_format}] local refs/tags/keep MUST survive glob NBSP rejection"
            );
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v2"]),
                commit_b,
                "[{ref_format}] remote refs/tags/v2 MUST remain untouched"
            );

            // 2d) 另一远端带 NBSP 尾缀的重叠映射 -> 远端删除 v3 必须检出跨远端冲突并拒绝
            let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("snap before other overlap")
                .state_version;
            let err_other_overlap = commands::repo_tag_delete_remote_with_sink_in_state(
                &state,
                TagDeleteRemoteRequest {
                    repo_id: repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: bare_a_url.clone(),
                    tag_name: "v3".to_string(),
                    expected_remote_object_oid: commit_b.clone(),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: format!("op-r6-p0-01-{ref_format}-other-overlap"),
                    expected_state_version: cur_v,
                },
                |_| {},
            )
            .await
            .expect_err("other remote NBSP fetch refspec overlap must be rejected");
            assert_eq!(err_other_overlap.code, AppErrorCode::InvalidInput);
            assert_eq!(
                err_other_overlap
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("overlapping_remote_fetch_refspec")
            );
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v3"]),
                commit_b
            );

            let _ = state.close_repo(&repo_id).await;
        });
    }
}

/// W4A-R5-P0-01：
/// 远端不存在 `refs/tags/v1`，但存在远端分支 `refs/heads/refs/tags/v1` 指向 commit A，本地轻量标签 `v1` 指向后继 commit B：
/// 1) 单推 `v1` 必须写前拒绝，远端分支 `refs/heads/refs/tags/v1` 的 OID 严格保持 commit A（绝不被快进移动），且不创建 `refs/tags/v1`；
/// 2) 全推 `TagPushMode::All` 遇到远端分支或 `refs/remotes/refs/tags/<name>` / `refs/tags/refs/tags/<name>` / `refs/remotes/refs/tags/<name>/HEAD` / 自定义弱匹配候选时，同样写前整批拒绝，远端分支 OID 与其他正常标签均保持原状；
/// 3) 清除冲突候选后正常推送成功创建 `refs/tags/v1`。
#[test]
fn r6_p0_02_tag_push_single_and_all_rejects_ambiguous_remote_branch_without_fast_forwarding() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r6-p0-02-ambig-push");
    let bare_a_url = fx.bare_a_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);

    // 远端不存在 refs/tags/v1，但存在可被 `<B>^{commit}:refs/tags/v1` 唯一强匹配并快进的远端分支 refs/heads/refs/tags/v1 -> commit_a
    fx.git_ok_in(
        &fx.bare_a,
        &["update-ref", "refs/heads/refs/tags/v1", &commit_a],
    );
    // 远端额外构造其他典型候选引用（refs/remotes/refs/tags/v2、refs/remotes/refs/tags/v3/HEAD、refs/custom/refs/tags/v4）
    fx.git_ok_in(
        &fx.bare_a,
        &["update-ref", "refs/remotes/refs/tags/v2", &commit_a],
    );
    fx.git_ok_in(
        &fx.bare_a,
        &["update-ref", "refs/remotes/refs/tags/v3/HEAD", &commit_a],
    );
    fx.git_ok_in(
        &fx.bare_a,
        &["update-ref", "refs/custom/refs/tags/v4", &commit_a],
    );

    // 本地轻量标签指向 commit_a 的后继 commit_b（满足快进条件）
    fx.git_ok_in(&fx.work_repo, &["tag", "v1", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v2", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v3", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v4", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-clean", &commit_b]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap = state.open_repo(&fx.work_repo).await.expect("open repo");
        let repo_id = snap.repo_id.clone();

        // 1. 单推 v1：必须写前拒绝，远端分支 refs/heads/refs/tags/v1 仍指向 commit_a
        let err_single = commands::repo_tag_push_with_sink_in_state(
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
                operation_id: "op-r6-p0-02-single-v1".to_string(),
                expected_state_version: snap.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("single push when remote has refs/heads/refs/tags/v1 MUST be rejected before write");
        assert_eq!(err_single.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_single
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("ambiguous_remote_tag_push_target")
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/heads/refs/tags/v1"]),
            commit_a,
            "remote branch refs/heads/refs/tags/v1 OID MUST remain commit_a (never fast-forwarded to commit_b)"
        );
        assert!(
            !fx.git_readonly_in(&fx.bare_a, &["show-ref", "--verify", "refs/tags/v1"])
                .status
                .success(),
            "refs/tags/v1 must not exist on remote after pre-write rejection"
        );

        // 同样验证 refs/remotes/refs/tags/v2、refs/remotes/refs/tags/v3/HEAD 与弱匹配 refs/custom/refs/tags/v4 单推均被写前拒绝
        for (tag, conflicting_ref) in [
            ("v2", "refs/remotes/refs/tags/v2"),
            ("v3", "refs/remotes/refs/tags/v3/HEAD"),
            ("v4", "refs/custom/refs/tags/v4"),
        ] {
            let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("snap before candidate check")
                .state_version;
            let err_cand = commands::repo_tag_push_with_sink_in_state(
                &state,
                TagPushRequest {
                    repo_id: repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: bare_a_url.clone(),
                    mode: TagPushMode::Single {
                        tag_name: tag.to_string(),
                    },
                    expected_tags: vec![TagPushExpectedRef {
                        tag_name: tag.to_string(),
                        object_oid: commit_b.clone(),
                    }],
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: format!("op-r6-p0-02-single-{tag}"),
                    expected_state_version: cur_v,
                },
                |_| {},
            )
            .await
            .expect_err("ambiguous remote candidate ref must reject tag_push before write");
            assert_eq!(err_cand.code, AppErrorCode::InvalidInput);
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", conflicting_ref]),
                commit_a,
                "remote candidate '{conflicting_ref}' OID must stay commit_a"
            );
        }

        // 2. 全推 TagPushMode::All：包含正常标签 v-clean 与冲突标签 v1..v4，整批写前拒绝且远端零写入
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before all reject")
            .state_version;
        let err_all = commands::repo_tag_push_with_sink_in_state(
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
                        tag_name: "v1".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v2".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v3".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v4".to_string(),
                        object_oid: commit_b.clone(),
                    },
                ],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r6-p0-02-all-reject".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect_err("Push All with ambiguous remote branch candidate MUST reject entire batch before write");
        assert_eq!(err_all.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/heads/refs/tags/v1"]),
            commit_a,
            "remote branch OID MUST remain commit_a after Push All rejection"
        );
        assert!(
            !fx.git_readonly_in(&fx.bare_a, &["show-ref", "--verify", "refs/tags/v-clean"])
                .status
                .success(),
            "v-clean must not be pushed when Push All is rejected pre-write"
        );

        // 3. 正向对比：删除远端冲突分支后，单推 v1 正常创建 refs/tags/v1
        fx.git_ok_in(&fx.bare_a, &["update-ref", "-d", "refs/heads/refs/tags/v1"]);
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before v1 ok")
            .state_version;
        let ok_v1 = commands::repo_tag_push_with_sink_in_state(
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
                operation_id: "op-r6-p0-02-single-v1-ok".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect("single push v1 must succeed once ambiguous remote branch is removed");
        assert!(ok_v1.all_succeeded);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v1"]),
            commit_b
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R5-P1-02：
/// 1) 仅存在非 UTF-8 原始字节本地标签 `v-\xe9`（`76 2D E9`）时：
///    试图以有损名 `v-\u{FFFD}` 单推或全推必须在写前明确拒绝，绝不推送成另一个 UTF-8 标签 `76 2D EF BF BD`；
/// 2) 原始非 UTF-8 标签 `v-\xe9`（指向 commit A）与真实合法 UTF-8 `v-\u{FFFD}`（`76 2D EF BF BD`，指向 commit B）同时并存时：
///    - 单推真实 `v-\u{FFFD}`（带 commit B）必须精准命中真实 UTF-8 标签并成功推送 commit B；
///    - 单推 `v-\u{FFFD}` 但携带 `v-\xe9` 的 commit A 时必须因 OID 不匹配拒绝（绝不误命中 `v-\xe9`）；
///    - 全推 `TagPushMode::All` 在存在非 UTF-8 标签时写前拒绝；删除非 UTF-8 标签后全推真实 `v-\u{FFFD}` 成功！
#[test]
fn r6_p1_02_non_utf8_tag_name_rejected_while_genuine_utf8_fffd_tag_pushes_losslessly() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r6-p1-02-nonutf8-tag");
    // 使用 reftable 后端确保跨文件系统（含 macOS APFS）均可创建原始字节 0xE9 标签名
    let work = create_work_repo_with_ref_format(&fx, "work-nonutf8", "reftable");
    let bare_a_url = fx.bare_a_url();
    let commit_b = fx.git_readonly_stdout_in(&work, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&work, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&work, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&work, &["push", "origin", "main"]);

    // 1. 先仅创建非 UTF-8 原始字节标签 `refs/tags/v-\xe9` -> commit_a
    let mut create_non_utf8 = Vec::new();
    create_non_utf8.extend_from_slice(b"create refs/tags/v-\xe9 ");
    create_non_utf8.extend_from_slice(commit_a.as_bytes());
    create_non_utf8.push(b'\n');
    run_git_update_ref_stdin_bytes(&fx, &work, &create_non_utf8);

    let fffd_tag_name = "v-\u{FFFD}".to_string();
    let fffd_full_ref_bytes = b"refs/tags/v-\xef\xbf\xbd".to_vec();
    let non_utf8_full_ref_bytes = b"refs/tags/v-\xe9".to_vec();

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&work).await.expect("open repo");
        let repo_id = snap0.repo_id.clone();

        // 1a) 仅存在 v-\xe9：用有损名 v-\u{FFFD} 单推 -> 必须写前明确拒绝且远端零创建
        let err_lossy_single = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: fffd_tag_name.clone(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: fffd_tag_name.clone(),
                    object_oid: commit_a.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r6-p1-02-lossy-single".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("non-UTF-8 tag name MUST NOT be pushed as U+FFFD UTF-8 tag");
        assert_eq!(err_lossy_single.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_lossy_single
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("non_utf8_tag_name_not_supported")
        );
        assert!(
            read_raw_refs_oid_bytes(&fx, &fx.bare_a, "refs/tags").is_empty(),
            "remote must have zero tags after rejecting non-UTF-8 single push"
        );

        // 1b) 仅存在 v-\xe9：全推 TagPushMode::All -> 必须写前拒绝
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before lossy all")
            .state_version;
        let err_lossy_all = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: fffd_tag_name.clone(),
                    object_oid: commit_a.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r6-p1-02-lossy-all".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect_err("Push All with non-UTF-8 local tag MUST be rejected before write");
        assert_eq!(err_lossy_all.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_lossy_all
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("non_utf8_tag_name_not_supported")
        );
        assert!(read_raw_refs_oid_bytes(&fx, &fx.bare_a, "refs/tags").is_empty());

        // 2. 同时并存非 UTF-8 `v-\xe9` (commit_a) 与真实合法 UTF-8 `v-\u{FFFD}` (commit_b)
        let mut create_fffd = Vec::new();
        create_fffd.extend_from_slice(b"create refs/tags/v-\xef\xbf\xbd ");
        create_fffd.extend_from_slice(commit_b.as_bytes());
        create_fffd.push(b'\n');
        run_git_update_ref_stdin_bytes(&fx, &work, &create_fffd);

        let local_raw_tags = read_raw_refs_oid_bytes(&fx, &work, "refs/tags");
        assert_eq!(local_raw_tags.get(&non_utf8_full_ref_bytes), Some(&commit_a));
        assert_eq!(local_raw_tags.get(&fffd_full_ref_bytes), Some(&commit_b));

        // 2a) 传入 v-\xe9 的 commit_a 单推 v-\u{FFFD} -> 必须拒绝（OID 属于非 UTF-8 标签而非真实 U+FFFD 标签）
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before wrong oid")
            .state_version;
        let err_wrong_oid = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: fffd_tag_name.clone(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: fffd_tag_name.clone(),
                    object_oid: commit_a.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r6-p1-02-coexist-wrong-oid".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect_err("OID belonging to non-UTF-8 tag must not match genuine U+FFFD tag");
        assert_eq!(err_wrong_oid.code, AppErrorCode::StaleState);

        // 2b) 单推真实合法 UTF-8 标签 v-\u{FFFD}（带 commit_b）-> 必须成功且远端精确写入 76 2D EF BF BD -> commit_b
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before genuine single")
            .state_version;
        let ok_genuine_single = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: fffd_tag_name.clone(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: fffd_tag_name.clone(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r6-p1-02-coexist-genuine-single".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect("genuine UTF-8 U+FFFD tag MUST be pushable losslessly");
        assert!(ok_genuine_single.all_succeeded);
        let remote_raw_tags = read_raw_refs_oid_bytes(&fx, &fx.bare_a, "refs/tags");
        assert_eq!(remote_raw_tags.len(), 1);
        assert_eq!(remote_raw_tags.get(&fffd_full_ref_bytes), Some(&commit_b));
        assert!(!remote_raw_tags.contains_key(&non_utf8_full_ref_bytes));

        // 2c) 并存状态下全推仍必须拒绝（避免静默漏推或改名非 UTF-8 标签）
        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before coexist all")
            .state_version;
        let err_coexist_all = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: fffd_tag_name.clone(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r6-p1-02-coexist-all".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect_err("Push All while non-UTF-8 tag coexists MUST reject pre-write");
        assert_eq!(err_coexist_all.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_coexist_all
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("non_utf8_tag_name_not_supported")
        );

        // 2d) 移除非 UTF-8 标签后，全推仅含真实合法 U+FFFD 标签必须成功
        let mut delete_non_utf8 = Vec::new();
        delete_non_utf8.extend_from_slice(b"delete refs/tags/v-\xe9 ");
        delete_non_utf8.extend_from_slice(commit_a.as_bytes());
        delete_non_utf8.push(b'\n');
        run_git_update_ref_stdin_bytes(&fx, &work, &delete_non_utf8);

        let cur_v = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap before genuine all")
            .state_version;
        let ok_genuine_all = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: fffd_tag_name.clone(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r6-p1-02-genuine-all".to_string(),
                expected_state_version: cur_v,
            },
            |_| {},
        )
        .await
        .expect("Push All with only genuine U+FFFD tag must succeed");
        assert!(ok_genuine_all.all_succeeded);

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R5-P1-03：
/// 在真实 `blob:none` 部分克隆 + 暂存“缺失原始 blob 删除 + 相似新增”重命名诱饵 + promisor 诱饵 `uploadpack` 夹具下：
/// 1) `repo_list_remotes` 绝不触发 `git status` 重命名检测与 promisor 懒加载，本地 `.git/objects` 逐字节不变且正常返回远端；
/// 2) `repo_list_tags` 绝不触发 `git status` 与 promisor 懒加载，在 Git >= 2.45 下正常列出本地对象标签；
/// 3) 模拟旧版 Git（2.40 / 2.44 / 未知）下，含标签的 partial clone 离线拒绝对象内容探测（零 promisor 触发、ODB 逐字节不变），无标签时直接返回空集；
/// 4) 当本地存在指向缺失 blob 对象的标签时，宿主 Git >= 2.45 下由 `--no-lazy-fetch` + `GIT_NO_LAZY_FETCH=1` 拦截离线失败，零 promisor 触发、ODB 逐字节不变。
#[test]
fn r6_p1_03_list_remotes_and_list_tags_avoid_full_status_and_protect_old_git_partial_clone() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r6-p1-03-partial-lists");
    fx.git_ok_in(&fx.bare_a, &["config", "uploadpack.allowfilter", "true"]);
    fx.git_ok_in(
        &fx.bare_a,
        &["config", "uploadpack.allowanysha1inwant", "true"],
    );
    let bare_a_url = fx.bare_a_url();

    let rename_base_body = "r6 partial clone rename detection probe line 1\nr6 partial clone rename detection probe line 2\nr6 partial clone rename detection probe line 3\n";
    fs::write(fx.work_repo.join("rename-src.txt"), rename_base_body)
        .expect("write rename-src.txt");
    fx.git_ok_in(&fx.work_repo, &["add", "rename-src.txt"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["commit", "-m", "feat: add rename-src for r6 partial clone"],
    );
    let commit_base = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let missing_blob_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD:rename-src.txt"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-present", "-m", "local commit tag", &commit_base],
    );
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-present"]);

    // 克隆真实 --filter=blob:none --no-checkout 部分克隆
    let partial_work = fx.root.path().join("partial-lists-work");
    let bare_a_file_url = format!("file://{bare_a_url}");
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
    fx.git_ok_in(&partial_work, &["read-tree", "HEAD"]);
    assert!(
        !local_odb_contains_oid_offline_r6(&fx, &partial_work, &missing_blob_oid),
        "rename-src.txt blob MUST be absent before test"
    );

    let promisor_log = fx.root.path().join("promisor-list-hit.log");
    let trap_uploadpack = fx.root.path().join("trap-list-upload-pack.sh");
    fs::write(
        &trap_uploadpack,
        format!(
            "#!/bin/sh\necho PROMISOR_LIST_FETCH_TRIGGERED >> \"{}\"\nexit 99\n",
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
        let snap0 = state
            .open_repo(&partial_work)
            .await
            .expect("open partial_work");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        // 在 open_repo 之后制造“暂存删除缺失 blob + 相似新增文件”的 git status 重命名预取诱饵，并挂载 promisor 陷阱
        fx.git_ok_in(&partial_work, &["rm", "--cached", "--", "rename-src.txt"]);
        fs::write(
            partial_work.join("rename-dst.txt"),
            format!("{rename_base_body}extra line 4\n"),
        )
        .expect("write rename-dst.txt");
        fx.git_ok_in(&partial_work, &["add", "rename-dst.txt"]);
        let odb_before = snapshot_dir_tree_digest_r6(&objects_dir);
        assert!(
            !local_odb_contains_oid_offline_r6(&fx, &partial_work, &missing_blob_oid),
            "missing blob MUST stay absent before calling list_remotes / list_tags"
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

        // 1. repo_list_remotes：绝不调用完整 git status，零 promisor 触发且 ODB 逐字节不变
        let remotes_resp = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("repo_list_remotes must succeed without status or promisor fetch");
        assert!(remotes_resp.remotes.iter().any(|r| r.name == "origin"));
        assert!(
            !promisor_log.exists(),
            "repo_list_remotes must NEVER trigger promisor upload-pack"
        );
        assert_eq!(
            snapshot_dir_tree_digest_r6(&objects_dir),
            odb_before,
            "ODB must remain byte-for-byte identical after repo_list_remotes"
        );

        // 2. repo_list_tags（宿主 Git >= 2.45）：零 status、零 promisor 触发，正常返回 v-present
        let tags_resp = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
        )
        .await
        .expect("repo_list_tags on Git >= 2.45 partial clone with local tag commit must succeed");
        assert!(tags_resp.tags.iter().any(|t| t.name == "v-present"));
        assert!(
            !promisor_log.exists(),
            "repo_list_tags must NEVER trigger promisor upload-pack"
        );
        assert_eq!(
            snapshot_dir_tree_digest_r6(&objects_dir),
            odb_before,
            "ODB must remain byte-for-byte identical after repo_list_tags"
        );

        // 3. 模拟 Git 2.40 / 2.44 / 未知版本：partial clone 含标签时离线拒绝对象内容探测，绝不触碰 promisor
        for (label, sim_ver) in [
            ("git-2-40", Some((2, 40))),
            ("git-2-44", Some((2, 44))),
            ("git-unknown", None),
        ] {
            let err_old = list_tags_for_session_with_hooks(
                &handle,
                &session,
                TagListRequest {
                    repo_id: repo_id.clone(),
                    verify_signatures: false,
                },
                handle.env_state(),
                TagListTestHooks {
                    simulated_git_version: Some(sim_ver),
                },
            )
            .await
            .expect_err("old Git partial clone with tags must reject object-reading metadata probe");
            assert_eq!(
                err_old
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(|v| v.as_str()),
                Some("partial_clone_offline_tag_metadata_requires_git_2_45"),
                "[{label}] must report explicit offline partial clone protection reason"
            );
            assert!(
                !promisor_log.exists(),
                "[{label}] old Git protection must NEVER trigger promisor"
            );
            assert_eq!(snapshot_dir_tree_digest_r6(&objects_dir), odb_before);
        }

        // 4. 在 partial clone 中新增指向缺失 blob 的轻量标签 v-missing-blob（直接写松散引用避免测试夹具自身触发 promisor）：
        //    Git >= 2.45 下 `--no-lazy-fetch` + `GIT_NO_LAZY_FETCH=1` 阻止隐式拉取，零 promisor 触发、ODB 逐字节不变
        let missing_tag_ref_path = partial_work
            .join(".git")
            .join("refs")
            .join("tags")
            .join("v-missing-blob");
        fs::create_dir_all(missing_tag_ref_path.parent().expect("tags dir"))
            .expect("create refs/tags dir");
        fs::write(&missing_tag_ref_path, format!("{missing_blob_oid}\n"))
            .expect("write loose ref pointing to missing promisor blob");
        let err_missing_blob_tag = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
        )
        .await
        .expect_err("tag pointing to missing blob must fail offline rather than lazy-fetching");
        assert_eq!(err_missing_blob_tag.code, AppErrorCode::GitCliFailed);
        assert!(
            !promisor_log.exists(),
            "tag pointing to missing blob must NEVER invoke promisor upload-pack"
        );
        assert_eq!(
            snapshot_dir_tree_digest_r6(&objects_dir),
            odb_before,
            "ODB must remain byte-for-byte identical even when a tag points to a missing promisor blob"
        );

        // 5. 当 partial clone 没有任何本地标签时，即便模拟 Git 2.40 也直接返回空列表（纯引用层零 ODB 访问）
        fx.git_ok_in(&partial_work, &["update-ref", "-d", "refs/tags/v-present"]);
        fs::remove_file(&missing_tag_ref_path).expect("remove v-missing-blob ref");
        let empty_old = list_tags_for_session_with_hooks(
            &handle,
            &session,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
            handle.env_state(),
            TagListTestHooks {
                simulated_git_version: Some(Some((2, 40))),
            },
        )
        .await
        .expect("empty tag list in partial clone on Git 2.40 must succeed ref-only");
        assert!(empty_old.tags.is_empty());
        assert!(!promisor_log.exists());
        assert_eq!(snapshot_dir_tree_digest_r6(&objects_dir), odb_before);

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R5-P1-06：
/// 用确定性屏障阻塞在 `repo_prepare_tag_delete_remote` 最终异步路径核验窗口，覆盖三种竞态：
/// 1) 等待期间取消该操作 -> 必须返回 `Cancelled`，绝不交付成功准备结果；
/// 2) 等待期间关闭仓库并重新打开完全相同的物理目录 -> 路径绑定不变但原会话已失效，必须返回 `StaleState`；
/// 3) 等待期间并发写入推进 `stateVersion` -> 必须返回 `StaleState`，绝不把旧 `configFingerprint` 与新版本拼成成功响应。
#[test]
fn r6_p1_06_prepare_tag_delete_remote_blocks_cancel_reopen_and_version_drift_in_final_verify() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r6-p1-06-prepare-verify");
    let bare_a_url = fx.bare_a_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-rem", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-rem"]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = Arc::new(fx.create_app_state());
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open repo");
        let repo_id = snap0.repo_id.clone();

        // 场景 A：最终异步路径核验窗口触发操作取消 -> 返回 Cancelled
        let enter_cancel = Arc::new(Barrier::new(2));
        let resume_cancel = Arc::new(Barrier::new(2));
        let enter_c = Arc::clone(&enter_cancel);
        let resume_c = Arc::clone(&resume_cancel);
        let state_c = Arc::clone(&state);
        let repo_c = repo_id.clone();
        let op_cancel = "op-r6-p1-06-cancel-in-final-verify".to_string();
        let op_cancel_req = op_cancel.clone();

        let task_cancel = tokio::spawn(async move {
            commands::repo_prepare_tag_delete_remote_in_state_with_hooks(
                &state_c,
                PrepareTagDeleteRemoteRequest {
                    repo_id: repo_c,
                    remote_name: "origin".to_string(),
                    tag_name: "v-rem".to_string(),
                    operation_id: op_cancel_req,
                    auth_mode: SyncAuthMode::NonInteractive,
                },
                PrepareTagDeleteRemoteTestHooks {
                    during_final_async_verify: Some(Box::new(move || {
                        enter_c.wait();
                        resume_c.wait();
                    })),
                    ..Default::default()
                },
            )
            .await
        });

        tokio::task::spawn_blocking(move || enter_cancel.wait())
            .await
            .expect("join enter_cancel");
        let cancel_status = crate::cancel_repo_operation(&op_cancel, Some(&repo_id))
            .expect("cancel active prepare operation");
        assert_eq!(cancel_status, commands::OperationCancelStatus::CancelledActive);
        tokio::task::spawn_blocking(move || resume_cancel.wait())
            .await
            .expect("join resume_cancel");

        let err_cancel = task_cancel
            .await
            .expect("join task_cancel")
            .expect_err("prepare cancelled during final async verify MUST fail with Cancelled");
        assert_eq!(err_cancel.code, AppErrorCode::Cancelled);

        // 场景 B：最终异步路径核验窗口中关闭仓库并重新打开完全相同的物理目录 -> 返回 StaleState
        let enter_reopen = Arc::new(Barrier::new(2));
        let resume_reopen = Arc::new(Barrier::new(2));
        let enter_r = Arc::clone(&enter_reopen);
        let resume_r = Arc::clone(&resume_reopen);
        let state_r = Arc::clone(&state);
        let repo_r = repo_id.clone();

        let task_reopen = tokio::spawn(async move {
            commands::repo_prepare_tag_delete_remote_in_state_with_hooks(
                &state_r,
                PrepareTagDeleteRemoteRequest {
                    repo_id: repo_r,
                    remote_name: "origin".to_string(),
                    tag_name: "v-rem".to_string(),
                    operation_id: "op-r6-p1-06-reopen-in-final-verify".to_string(),
                    auth_mode: SyncAuthMode::NonInteractive,
                },
                PrepareTagDeleteRemoteTestHooks {
                    during_final_async_verify: Some(Box::new(move || {
                        enter_r.wait();
                        resume_r.wait();
                    })),
                    ..Default::default()
                },
            )
            .await
        });

        tokio::task::spawn_blocking(move || enter_reopen.wait())
            .await
            .expect("join enter_reopen");
        state
            .close_repo(&repo_id)
            .await
            .expect("close repo during final async verify");
        let reopened = state
            .open_repo(&fx.work_repo)
            .await
            .expect("reopen identical physical repo during final async verify");
        assert_eq!(reopened.repo_id, repo_id);
        tokio::task::spawn_blocking(move || resume_reopen.wait())
            .await
            .expect("join resume_reopen");

        let err_reopen = task_reopen
            .await
            .expect("join task_reopen")
            .expect_err("prepare across close+reopen of same physical dir MUST fail with StaleState");
        assert_eq!(err_reopen.code, AppErrorCode::StaleState);

        // 场景 C：最终异步路径核验窗口中并发写入推进了 stateVersion -> 返回 StaleState，绝不混拼旧指纹与新版本
        let enter_drift = Arc::new(Barrier::new(2));
        let resume_drift = Arc::new(Barrier::new(2));
        let enter_d = Arc::clone(&enter_drift);
        let resume_d = Arc::clone(&resume_drift);
        let state_d = Arc::clone(&state);
        let repo_d = repo_id.clone();

        let task_drift = tokio::spawn(async move {
            commands::repo_prepare_tag_delete_remote_in_state_with_hooks(
                &state_d,
                PrepareTagDeleteRemoteRequest {
                    repo_id: repo_d,
                    remote_name: "origin".to_string(),
                    tag_name: "v-rem".to_string(),
                    operation_id: "op-r6-p1-06-version-drift".to_string(),
                    auth_mode: SyncAuthMode::NonInteractive,
                },
                PrepareTagDeleteRemoteTestHooks {
                    during_final_async_verify: Some(Box::new(move || {
                        enter_d.wait();
                        resume_d.wait();
                    })),
                    ..Default::default()
                },
            )
            .await
        });

        tokio::task::spawn_blocking(move || enter_drift.wait())
            .await
            .expect("join enter_drift");
        let created = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-bump-version".to_string(),
                kind: TagKind::Lightweight,
                target_ref: "HEAD".to_string(),
                expected_target_oid: commit_b.clone(),
                message: None,
                sign: false,
                signing_key: None,
                operation_id: "op-r6-p1-06-bump-version".to_string(),
                expected_state_version: reopened.state_version,
            },
        )
        .await
        .expect("advance repo stateVersion concurrently");
        assert!(created.snapshot.state_version > reopened.state_version);
        tokio::task::spawn_blocking(move || resume_drift.wait())
            .await
            .expect("join resume_drift");

        let err_drift = task_drift
            .await
            .expect("join task_drift")
            .expect_err("prepare MUST reject combining old fingerprint with new stateVersion");
        assert_eq!(err_drift.code, AppErrorCode::StaleState);
        assert_eq!(
            err_drift
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("prepare_tag_delete_remote_state_drifted")
        );

        let _ = state.close_repo(&repo_id).await;
    });
}
