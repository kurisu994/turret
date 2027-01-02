//! M2 Wave 1A 第 5 轮 6 项定点收口端到端回归集成测试（覆盖 R3-05 原脏路径 Hook 改写、R4-01 正向 Checkout Hook 仅改工作区、R3-11 空目标树外部/info 属性核验、R3-19 本地删除文件经大小写改名合并再撤销）

use super::*;
use turret_lib::commands::repo_close_in_state;

/// R3-05：快进合并原脏路径（合并前暂存+工作区均为 B，或暂存 B + 工作区 C）若被 `post-merge` Hook
/// 仅改工作区为新内容（C 或 D），不得豁免工作区归属校验，必须跳过自动撤销记录防止覆盖 Hook 写入的内容；
/// 同时验证无 Hook 篡改时保留既有工作区编辑的合法场景不受影响。
#[test]
fn undo_r3_05_ff_merge_pre_staged_dirty_path_post_merge_hook_worktree_edit_blocked() {
    // 场景 1（精确复现 R3-05）：main=A, topic=B，合并前暂存 B 且工作区 B，post-merge Hook 仅改工作区为 C -> 必须阻断撤销记录
    {
        let h = IsolatedUndoHarness::new("turret-r305-r5-staged-b-hook-c");
        let repo_dir = h.init_seeded_repo("repo");
        fs::write(repo_dir.join("f.txt"), "A\n").expect("write A");
        h.run_git(&repo_dir, &["add", "f.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "main f=A"]);

        h.run_git(&repo_dir, &["checkout", "-b", "topic"]);
        fs::write(repo_dir.join("f.txt"), "B\n").expect("write B");
        h.run_git(&repo_dir, &["add", "f.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "topic f=B"]);
        h.run_git(&repo_dir, &["checkout", "main"]);

        // 合并前将 f.txt 暂存为 B，工作区同样为 B
        fs::write(repo_dir.join("f.txt"), "B\n").expect("stage B");
        h.run_git(&repo_dir, &["add", "f.txt"]);

        // 安装 post-merge Hook：仅修改工作区 f.txt 为 C（不执行 git add）
        let hooks_dir = repo_dir.join(".git").join("hooks");
        fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
        let post_merge = hooks_dir.join("post-merge");
        fs::write(&post_merge, "#!/bin/sh\nset -e\nprintf 'C\\n' > f.txt\n")
            .expect("write post-merge");
        turret_lib::platform::set_executable_permissions(&post_merge).expect("chmod +x");
        h.run_git(&repo_dir, &["config", "--unset", "core.hooksPath"]);

        let rt = build_rt();
        rt.block_on(async {
            let snap0 = repo_open_in_state(
                &h.state,
                repo_dir.to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open");

            let _ = repo_merge_branch_in_state(
                &h.state,
                MergeBranchRequest {
                    repo_id: snap0.repo_id.clone(),
                    source_ref: "refs/heads/topic".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-r305-r5-merge-1".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("ff merge succeeds");

            assert_eq!(h.run_git(&repo_dir, &["show", ":f.txt"]), "B");
            assert_eq!(
                fs::read_to_string(repo_dir.join("f.txt")).expect("read C"),
                "C\n"
            );
            let st = repo_get_undo_state_in_state(
                &h.state,
                UndoStateRequest {
                    repo_id: snap0.repo_id.clone(),
                },
            )
            .await
            .expect("undo state");
            assert!(
                !st.can_undo && st.last_skipped_reason.is_some(),
                "R3-05: post-merge hook worktree edit C on pre-staged dirty path must skip undo record: {st:?}"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }

    // 场景 2（暂存 B + 工作区 C，post-merge Hook 改为 D -> 必须阻断；无 Hook 时合法保留 C）
    {
        let h = IsolatedUndoHarness::new("turret-r305-r5-staged-b-wt-c-hook-d");
        let repo_dir = h.init_seeded_repo("repo");
        fs::write(repo_dir.join("f.txt"), "A\n").expect("write A");
        h.run_git(&repo_dir, &["add", "f.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "main f=A"]);

        h.run_git(&repo_dir, &["checkout", "-b", "topic"]);
        fs::write(repo_dir.join("f.txt"), "B\n").expect("write B");
        h.run_git(&repo_dir, &["add", "f.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "topic f=B"]);
        h.run_git(&repo_dir, &["checkout", "main"]);

        fs::write(repo_dir.join("f.txt"), "B\n").expect("stage B");
        h.run_git(&repo_dir, &["add", "f.txt"]);
        fs::write(repo_dir.join("f.txt"), "C-pre\n").expect("edit C-pre");

        let hooks_dir = repo_dir.join(".git").join("hooks");
        fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
        let post_merge = hooks_dir.join("post-merge");
        fs::write(&post_merge, "#!/bin/sh\nset -e\nprintf 'D-hook\\n' > f.txt\n")
            .expect("write post-merge");
        turret_lib::platform::set_executable_permissions(&post_merge).expect("chmod +x");
        h.run_git(&repo_dir, &["config", "--unset", "core.hooksPath"]);

        let rt = build_rt();
        rt.block_on(async {
            let snap0 = repo_open_in_state(
                &h.state,
                repo_dir.to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open");

            let _ = repo_merge_branch_in_state(
                &h.state,
                MergeBranchRequest {
                    repo_id: snap0.repo_id.clone(),
                    source_ref: "refs/heads/topic".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-r305-r5-merge-2".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("ff merge succeeds");

            assert_eq!(
                fs::read_to_string(repo_dir.join("f.txt")).expect("read D"),
                "D-hook\n"
            );
            let st = repo_get_undo_state_in_state(
                &h.state,
                UndoStateRequest {
                    repo_id: snap0.repo_id.clone(),
                },
            )
            .await
            .expect("undo state");
            assert!(
                !st.can_undo && st.last_skipped_reason.is_some(),
                "R3-05: hook changing pre-dirty worktree C->D must skip undo record: {st:?}"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }

    // 场景 3（正向对照）：无 Hook 篡改，合并前暂存 B + 工作区 C -> 正常入栈且撤销保留工作区 C 与 Index B
    {
        let h = IsolatedUndoHarness::new("turret-r305-r5-preserve-c-ok");
        let repo_dir = h.init_seeded_repo("repo");
        fs::write(repo_dir.join("f.txt"), "A\n").expect("write A");
        h.run_git(&repo_dir, &["add", "f.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "main f=A"]);
        let main_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

        h.run_git(&repo_dir, &["checkout", "-b", "topic"]);
        fs::write(repo_dir.join("f.txt"), "B\n").expect("write B");
        h.run_git(&repo_dir, &["add", "f.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "topic f=B"]);
        h.run_git(&repo_dir, &["checkout", "main"]);

        fs::write(repo_dir.join("f.txt"), "B\n").expect("stage B");
        h.run_git(&repo_dir, &["add", "f.txt"]);
        fs::write(repo_dir.join("f.txt"), "C-pre\n").expect("edit C-pre");

        let rt = build_rt();
        rt.block_on(async {
            let snap0 = repo_open_in_state(
                &h.state,
                repo_dir.to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open");

            let merged = repo_merge_branch_in_state(
                &h.state,
                MergeBranchRequest {
                    repo_id: snap0.repo_id.clone(),
                    source_ref: "refs/heads/topic".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-r305-r5-merge-ok".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("ff merge succeeds");

            let pv = repo_preview_undo_in_state(
                &h.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview");
            assert!(pv.can_execute && !pv.has_external_changes);

            let _ = repo_execute_undo_in_state(
                &h.state,
                ExecuteUndoRequest {
                    repo_id: snap0.repo_id.clone(),
                    entry_id: pv.entry_id,
                    revalidation_token: pv.revalidation_token,
                    allow_overwrite_external_changes: false,
                    operation_id: "op-r305-r5-undo-ok".to_string(),
                    expected_state_version: merged.snapshot.state_version,
                    expected_index_version: Some(merged.snapshot.index_version),
                },
            )
            .await
            .expect("undo preserves C-pre");
            assert_eq!(h.run_git(&repo_dir, &["rev-parse", "HEAD"]), main_oid);
            assert_eq!(h.run_git(&repo_dir, &["show", ":f.txt"]), "B");
            assert_eq!(
                fs::read_to_string(repo_dir.join("f.txt")).expect("read C-pre"),
                "C-pre\n"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }
}

/// R4-01：正向 Checkout 的 `post-checkout` Hook 仅修改重合暂存路径的工作区内容为 v3（不执行 `git add`）时，
/// 必须在写后采集阶段即识破并跳过自动撤销记录，绝不放行后续 R3-13 归位与恢复流程静默覆盖 v3。
#[test]
fn undo_r4_01_forward_checkout_post_checkout_hook_worktree_only_on_overlapping_staged_path_blocked()
{
    let h = IsolatedUndoHarness::new("turret-r401-hook-worktree-v3");
    let repo_dir = h.init_seeded_repo("repo");

    fs::write(repo_dir.join("overlap.txt"), "v1\n").expect("write v1");
    h.run_git(&repo_dir, &["add", "overlap.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "main v1"]);

    h.run_git(&repo_dir, &["checkout", "-b", "topic"]);
    fs::write(repo_dir.join("overlap.txt"), "v2\n").expect("write v2");
    h.run_git(&repo_dir, &["add", "overlap.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "topic v2"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    // 切前暂存 overlap.txt = v2，工作区同样为 v2
    fs::write(repo_dir.join("overlap.txt"), "v2\n").expect("stage v2");
    h.run_git(&repo_dir, &["add", "overlap.txt"]);

    // 安装真实 post-checkout Hook：仅改写工作区 overlap.txt 为 v3（不执行 git add），退出 0
    let hooks_dir = repo_dir.join(".git").join("hooks");
    fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
    let post_co = hooks_dir.join("post-checkout");
    fs::write(
        &post_co,
        "#!/bin/sh\nset -e\nprintf 'v3-from-post-checkout-hook\\n' > overlap.txt\n",
    )
    .expect("write post-checkout");
    turret_lib::platform::set_executable_permissions(&post_co).expect("chmod +x");
    h.run_git(&repo_dir, &["config", "--unset", "core.hooksPath"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        let co = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r401-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("forward checkout succeeds");
        assert_eq!(co.snapshot.head_branch.as_deref(), Some("topic"));
        assert_eq!(h.run_git(&repo_dir, &["show", ":overlap.txt"]), "v2");
        assert_eq!(
            fs::read_to_string(repo_dir.join("overlap.txt")).expect("read v3"),
            "v3-from-post-checkout-hook\n"
        );

        let st = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state");
        assert!(
            !st.can_undo && st.last_skipped_reason.is_some(),
            "R4-01: post-checkout hook modifying overlapping staged file worktree v2->v3 must skip undo record: {st:?}"
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

/// R3-11：目标提交树没有任何 `.gitattributes` 时，不得直接跳过目标属性校验，仍须在空隔离工作区中核对
/// `core.attributesFile` 与 `.git/info/attributes` 等仓库级外部过滤属性，防止当前分支通过 `-filter`
/// 掩盖切回后重新生效的外部 smudge/process 过滤器。
#[test]
fn undo_r3_11_target_tree_without_gitattributes_still_checks_external_and_info_attributes() {
    // 场景 1：`core.attributesFile` 声明外部过滤属性，main 无 .gitattributes，topic 新增 .gitattributes 设为 -filter
    {
        let h = IsolatedUndoHarness::new("turret-r311-r5-core-attrfile");
        let repo_dir = h.init_seeded_repo("repo");
        let ext_attrs_path = h.root_path().join("external.gitattributes");
        let smudge_marker = h.root_path().join("ext_smudge.marker");
        fs::write(&ext_attrs_path, "asset.bin filter=extspy\n").expect("write external attrs");

        // main（目标回退树）：没有 .gitattributes
        fs::write(repo_dir.join("asset.bin"), "oid-v1\n").expect("write asset v1");
        h.run_git(&repo_dir, &["add", "asset.bin"]);
        h.run_git(&repo_dir, &["commit", "-m", "main without gitattributes"]);

        // topic 分支：新增 .gitattributes 通过 -filter 关闭该过滤器并修改 asset.bin
        h.run_git(&repo_dir, &["checkout", "-b", "topic-unset-filter"]);
        fs::write(repo_dir.join(".gitattributes"), "asset.bin -filter\n")
            .expect("write topic -filter");
        fs::write(repo_dir.join("asset.bin"), "oid-v2\n").expect("write asset v2");
        h.run_git(&repo_dir, &["add", ".gitattributes", "asset.bin"]);
        h.run_git(&repo_dir, &["commit", "-m", "topic unsets filter"]);
        h.run_git(&repo_dir, &["checkout", "main"]);

        let rt = build_rt();
        rt.block_on(async {
            let snap0 = repo_open_in_state(
                &h.state,
                repo_dir.to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open");

            let _ = repo_checkout_ref_in_state(
                &h.state,
                CheckoutRefRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_ref: "refs/heads/topic-unset-filter".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    expected_target_oid: None,
                    operation_id: "op-r311-r5-co-1".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("checkout topic");

            // 切到 topic 后配置 core.attributesFile 与 smudge 过滤器：当前分支上 asset.bin 的 filter 为 unset，
            // 但切回无 .gitattributes 的 main 后 core.attributesFile 会重新生效！
            let spy_script = h.root_path().join("spy-ext-smudge.sh");
            fs::write(
                &spy_script,
                format!(
                    "#!/bin/sh\necho smudge > '{}'\ncat\n",
                    smudge_marker.display()
                ),
            )
            .expect("write spy script");
            turret_lib::platform::set_executable_permissions(&spy_script).expect("chmod +x");
            h.run_git(
                &repo_dir,
                &[
                    "config",
                    "--local",
                    "core.attributesFile",
                    &ext_attrs_path.to_string_lossy(),
                ],
            );
            h.run_git(
                &repo_dir,
                &[
                    "config",
                    "--local",
                    "filter.extspy.smudge",
                    &format!("'{}'", spy_script.display()),
                ],
            );
            assert!(
                h.run_git(&repo_dir, &["check-attr", "filter", "asset.bin"])
                    .contains("unset"),
                "sanity: current topic branch must evaluate filter as unset"
            );

            let pv = repo_preview_undo_in_state(
                &h.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview undo");
            assert!(
                !pv.can_execute && pv.blocking_reason.is_some(),
                "R3-11: target tree without .gitattributes must still detect core.attributesFile filter conflict: {pv:?}"
            );
            assert!(
                !smudge_marker.exists(),
                "R3-11: smudge filter must never be executed during target attr check"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }

    // 场景 2：`.git/info/attributes` 声明子路径过滤属性，main 无 .gitattributes，topic 新增 .gitattributes 设为 -filter
    {
        let h = IsolatedUndoHarness::new("turret-r311-r5-info-attrs");
        let repo_dir = h.init_seeded_repo("repo");
        let smudge_marker = h.root_path().join("info_smudge.marker");

        fs::create_dir_all(repo_dir.join("sub")).expect("mkdir sub");
        fs::write(repo_dir.join("sub").join("asset.bin"), "sub-v1\n").expect("write sub asset v1");
        h.run_git(&repo_dir, &["add", "sub/asset.bin"]);
        h.run_git(&repo_dir, &["commit", "-m", "main without gitattributes"]);

        h.run_git(&repo_dir, &["checkout", "-b", "topic-unset-info"]);
        fs::write(repo_dir.join(".gitattributes"), "sub/asset.bin -filter\n")
            .expect("write topic -filter");
        fs::write(repo_dir.join("sub").join("asset.bin"), "sub-v2\n").expect("write sub asset v2");
        h.run_git(&repo_dir, &["add", ".gitattributes", "sub/asset.bin"]);
        h.run_git(&repo_dir, &["commit", "-m", "topic unsets sub filter"]);
        h.run_git(&repo_dir, &["checkout", "main"]);

        let rt = build_rt();
        rt.block_on(async {
            let snap0 = repo_open_in_state(
                &h.state,
                repo_dir.to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open");

            let _ = repo_checkout_ref_in_state(
                &h.state,
                CheckoutRefRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_ref: "refs/heads/topic-unset-info".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    expected_target_oid: None,
                    operation_id: "op-r311-r5-co-2".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("checkout topic");

            let info_dir = repo_dir.join(".git").join("info");
            fs::create_dir_all(&info_dir).expect("mkdir info");
            fs::write(
                info_dir.join("attributes"),
                "sub/asset.bin filter=infospy\n",
            )
            .expect("write info/attributes");

            let spy_script = h.root_path().join("spy-info-smudge.sh");
            fs::write(
                &spy_script,
                format!(
                    "#!/bin/sh\necho smudge > '{}'\ncat\n",
                    smudge_marker.display()
                ),
            )
            .expect("write spy script");
            turret_lib::platform::set_executable_permissions(&spy_script).expect("chmod +x");
            h.run_git(
                &repo_dir,
                &[
                    "config",
                    "--local",
                    "filter.infospy.smudge",
                    &format!("'{}'", spy_script.display()),
                ],
            );

            let pv = repo_preview_undo_in_state(
                &h.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview undo");
            assert!(
                !pv.can_execute && pv.blocking_reason.is_some(),
                "R3-11: target tree without .gitattributes must still detect .git/info/attributes filter conflict: {pv:?}"
            );
            assert!(
                !smudge_marker.exists(),
                "R3-11: smudge filter must never execute during info/attributes check"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }
}

/// R3-11（相对与 `~/` `core.attributesFile` 回归）：目标提交树无 `.gitattributes`、当前分支以 `-filter` 关闭过滤器时，
/// 隔离目标工作区执行 `git check-attr` 必须将相对 `core.attributesFile`（如 `../external.gitattributes`）按真实工作区根目录
/// 解析为绝对路径并通过 `-c` 传入（同时兼容 `~/` 展开与不存在路径的安全降级，且绝不修改仓库配置）。
#[test]
fn undo_r3_11_target_tree_without_gitattributes_checks_relative_core_attributes_file() {
    struct AttrCase {
        prefix: &'static str,
        config_value: &'static str,
        write_to_home: bool,
        write_to_root: bool,
        expect_blocked: bool,
        op_id: &'static str,
    }

    let cases = [
        AttrCase {
            prefix: "turret-r311-r6-rel-attrfile",
            config_value: "../external.gitattributes",
            write_to_home: false,
            write_to_root: true,
            expect_blocked: true,
            op_id: "op-r311-r6-co-rel",
        },
        AttrCase {
            prefix: "turret-r311-r6-tilde-attrfile",
            config_value: "~/home-external.gitattributes",
            write_to_home: true,
            write_to_root: false,
            expect_blocked: true,
            op_id: "op-r311-r6-co-tilde",
        },
        AttrCase {
            prefix: "turret-r311-r6-missing-rel-attrfile",
            config_value: "../missing-external.gitattributes",
            write_to_home: false,
            write_to_root: false,
            expect_blocked: false,
            op_id: "op-r311-r6-co-missing",
        },
    ];

    for case in cases {
        let h = IsolatedUndoHarness::new(case.prefix);
        let repo_dir = h.init_seeded_repo("repo");
        let smudge_marker = h.root_path().join("ext_smudge.marker");
        if case.write_to_root {
            fs::write(
                h.root_path().join("external.gitattributes"),
                "asset.bin filter=extspy\n",
            )
            .expect("write relative external attrs");
        }
        if case.write_to_home {
            fs::write(
                h.git_home.join("home-external.gitattributes"),
                "asset.bin filter=extspy\n",
            )
            .expect("write tilde external attrs");
        }

        // main（目标回退树）：没有 .gitattributes
        fs::write(repo_dir.join("asset.bin"), "oid-v1\n").expect("write asset v1");
        h.run_git(&repo_dir, &["add", "asset.bin"]);
        h.run_git(&repo_dir, &["commit", "-m", "main without gitattributes"]);

        // topic 分支：新增 .gitattributes 通过 -filter 关闭该过滤器并修改 asset.bin
        h.run_git(&repo_dir, &["checkout", "-b", "topic-unset-filter"]);
        fs::write(repo_dir.join(".gitattributes"), "asset.bin -filter\n")
            .expect("write topic -filter");
        fs::write(repo_dir.join("asset.bin"), "oid-v2\n").expect("write asset v2");
        h.run_git(&repo_dir, &["add", ".gitattributes", "asset.bin"]);
        h.run_git(&repo_dir, &["commit", "-m", "topic unsets filter"]);
        h.run_git(&repo_dir, &["checkout", "main"]);

        let rt = build_rt();
        rt.block_on(async {
            let snap0 = repo_open_in_state(
                &h.state,
                repo_dir.to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open");

            let _ = repo_checkout_ref_in_state(
                &h.state,
                CheckoutRefRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_ref: "refs/heads/topic-unset-filter".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    expected_target_oid: None,
                    operation_id: case.op_id.to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("checkout topic");

            let spy_script = h.root_path().join("spy-ext-smudge.sh");
            fs::write(
                &spy_script,
                format!(
                    "#!/bin/sh\necho smudge > '{}'\ncat\n",
                    smudge_marker.display()
                ),
            )
            .expect("write spy script");
            turret_lib::platform::set_executable_permissions(&spy_script).expect("chmod +x");
            h.run_git(
                &repo_dir,
                &[
                    "config",
                    "--local",
                    "core.attributesFile",
                    case.config_value,
                ],
            );
            h.run_git(
                &repo_dir,
                &[
                    "config",
                    "--local",
                    "filter.extspy.smudge",
                    &format!("'{}'", spy_script.display()),
                ],
            );
            assert!(
                h.run_git(&repo_dir, &["check-attr", "filter", "asset.bin"])
                    .contains("unset"),
                "sanity: current topic branch must evaluate filter as unset for {}",
                case.config_value
            );

            let pv = repo_preview_undo_in_state(
                &h.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview undo");
            if case.expect_blocked {
                assert!(
                    !pv.can_execute && pv.blocking_reason.is_some(),
                    "R3-11: core.attributesFile={} must block preview in isolated target worktree: {pv:?}",
                    case.config_value
                );
            } else {
                assert!(
                    pv.can_execute && pv.blocking_reason.is_none(),
                    "R3-11: nonexistent core.attributesFile={} must safely degrade without blocking: {pv:?}",
                    case.config_value
                );
            }
            assert!(
                !smudge_marker.exists(),
                "R3-11: smudge filter must never execute for {}",
                case.config_value
            );
            assert_eq!(
                h.run_git(&repo_dir, &["config", "--local", "--get", "core.attributesFile"]),
                case.config_value,
                "R3-11: preview must never mutate repository core.attributesFile config"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }
}

/// R3-19：原被跟踪文件 `Foo.txt` 已被用户本地删除（未暂存，`pre_state == Missing`），随后快进合并将其
/// 大小写改名为 `foo.txt` 并同时修改 `z.txt`。在大小写不敏感卷上撤销合并时，别名刷新必须纳入
/// `pre_state == Missing` 的捕获项，绝不能中途报 `StaleState` 导致后续 `z.txt` 未恢复。
#[test]
fn undo_r3_19_merge_undo_locally_deleted_file_with_case_only_rename_succeeds() {
    let h = IsolatedUndoHarness::new("turret-r319-r5-missing-alias");
    let repo_dir = h.init_seeded_repo("repo");

    fs::write(repo_dir.join("Foo.txt"), "case-content-v1\n").expect("write Foo.txt");
    fs::write(repo_dir.join("z.txt"), "z-v1\n").expect("write z.txt");
    h.run_git(&repo_dir, &["add", "Foo.txt", "z.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "add Foo.txt and z.txt"]);
    let pre_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    h.run_git(&repo_dir, &["checkout", "-b", "rename-case"]);
    h.run_git(&repo_dir, &["mv", "Foo.txt", "foo.txt"]);
    fs::write(repo_dir.join("z.txt"), "z-v2\n").expect("edit z.txt");
    h.run_git(&repo_dir, &["add", "z.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "rename Foo.txt -> foo.txt and edit z.txt"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    // 在工作区本地删除 Foo.txt（未暂存，使写前捕获项 pre_state == Missing）
    fs::remove_file(repo_dir.join("Foo.txt")).expect("locally delete Foo.txt");

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        let merged = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: snap0.repo_id.clone(),
                source_ref: "refs/heads/rename-case".to_string(),
                no_fast_forward: false,
                operation_id: "op-r319-r5-merge".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("ff merge case-only rename with locally deleted Foo.txt");
        assert_eq!(
            fs::read_to_string(repo_dir.join("z.txt")).expect("read z-v2"),
            "z-v2\n"
        );
        assert!(repo_dir.join("foo.txt").exists());

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview undo");
        assert!(
            pv.can_execute && !pv.has_external_changes,
            "R3-19: merge undo with pre_state == Missing case alias must be executable cleanly: {pv:?}"
        );

        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r319-r5-undo".to_string(),
                expected_state_version: merged.snapshot.state_version,
                expected_index_version: Some(merged.snapshot.index_version),
            },
        )
        .await
        .expect("R3-19: undo must NOT fail with StaleState on Missing case alias and must restore z.txt");

        assert_eq!(h.run_git(&repo_dir, &["rev-parse", "HEAD"]), pre_oid);
        assert_eq!(
            fs::read_to_string(repo_dir.join("z.txt")).expect("read restored z-v1"),
            "z-v1\n",
            "R3-19: z.txt after Foo.txt must be completely restored to z-v1"
        );
        assert!(
            fs::symlink_metadata(repo_dir.join("Foo.txt")).is_err()
                && fs::symlink_metadata(repo_dir.join("foo.txt")).is_err(),
            "R3-19: original local deletion of Foo.txt must be preserved"
        );
        let status = h.run_git(&repo_dir, &["status", "--porcelain"]);
        assert!(
            status.contains("D Foo.txt"),
            "R3-19: git status must reflect original unstaged deletion of Foo.txt, got: {status}"
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}
