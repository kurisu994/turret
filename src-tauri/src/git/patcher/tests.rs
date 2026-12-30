use super::*;
use crate::ipc::AppErrorCode;

fn make_two_hunk_diff(eol: &[u8], no_newline_eof: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"diff --git a/sample.txt b/sample.txt\n");
    out.extend_from_slice(b"index 1111111..2222222 100644\n");
    out.extend_from_slice(b"--- a/sample.txt\n");
    out.extend_from_slice(b"+++ b/sample.txt\n");
    // Hunk 0：修改第 2 行并新增一行
    out.extend_from_slice(b"@@ -1,4 +1,5 @@\n");
    out.extend_from_slice(b" line1");
    out.extend_from_slice(eol);
    out.extend_from_slice(b"-line2-old");
    out.extend_from_slice(eol);
    out.extend_from_slice(b"+line2-new");
    out.extend_from_slice(eol);
    out.extend_from_slice(b"+line2-extra");
    out.extend_from_slice(eol);
    out.extend_from_slice(b" line3");
    out.extend_from_slice(eol);
    out.extend_from_slice(b" line4");
    out.extend_from_slice(eol);
    // Hunk 1：文件尾部删改
    out.extend_from_slice(b"@@ -18,3 +19,3 @@\n");
    out.extend_from_slice(b" line18");
    out.extend_from_slice(eol);
    out.extend_from_slice(b"-line19-old");
    out.extend_from_slice(eol);
    out.extend_from_slice(b"+line19-new");
    out.extend_from_slice(eol);
    out.extend_from_slice(b" line20");
    if no_newline_eof {
        out.extend_from_slice(if eol == b"\r\n" { b"\r\n" } else { b"\n" });
        out.extend_from_slice(b"\\ No newline at end of file\n");
    } else {
        out.extend_from_slice(eol);
    }
    out
}

#[test]
fn patcher_preserves_lf_crlf_and_no_newline_matrix_for_single_hunk() {
    for (label, eol, no_nl) in [
        ("LF + trailing newline", &b"\n"[..], false),
        ("LF + no trailing newline", &b"\n"[..], true),
        ("CRLF + trailing newline", &b"\r\n"[..], false),
        ("CRLF + no trailing newline", &b"\r\n"[..], true),
    ] {
        let raw = make_two_hunk_diff(eol, no_nl);

        // 提取 Hunk 0
        let h0 = build_single_hunk_patch(&HunkPatchBuildInput {
            raw_diff_bytes: &raw,
            target_repo_path: "sample.txt",
            basis: DiffBasis::Unstaged,
            action: HunkAction::Stage,
            hunk_index: 0,
            hunk_id: Some("hunk-0"),
            ignore_whitespace: false,
            is_untracked_file: false,
            is_intent_to_add: false,
        })
        .unwrap_or_else(|e| panic!("{label} hunk 0 failed: {e}"));

        assert_eq!(h0.total_hunks, 2, "{label}");
        assert_eq!(h0.hunk_id, "hunk-0");
        assert_eq!(h0.git_apply_args, vec!["--whitespace=nowarn", "--cached"]);
        assert!(
            h0.patch_bytes.windows(10).any(|w| w == b"+line2-new"),
            "{label} must contain hunk 0 change"
        );
        assert!(
            !h0.patch_bytes.windows(11).any(|w| w == b"+line19-new"),
            "{label} must not leak hunk 1 change"
        );
        if eol == b"\r\n" {
            assert!(
                h0.patch_bytes.windows(12).any(|w| w == b"+line2-new\r\n"),
                "{label} must preserve CRLF bytes verbatim"
            );
        }

        // 提取 Hunk 1（包含可选 No newline at end of file）
        let h1 = build_single_hunk_patch(&HunkPatchBuildInput {
            raw_diff_bytes: &raw,
            target_repo_path: "sample.txt",
            basis: DiffBasis::Unstaged,
            action: HunkAction::Discard,
            hunk_index: 1,
            hunk_id: Some("hunk-1"),
            ignore_whitespace: false,
            is_untracked_file: false,
            is_intent_to_add: false,
        })
        .unwrap_or_else(|e| panic!("{label} hunk 1 failed: {e}"));

        assert_eq!(h1.git_apply_args, vec!["--whitespace=nowarn", "--reverse"]);
        assert!(
            h1.patch_bytes.windows(11).any(|w| w == b"+line19-new"),
            "{label} must contain hunk 1 change"
        );
        assert!(
            !h1.patch_bytes.windows(10).any(|w| w == b"+line2-new"),
            "{label} must not leak hunk 0 change"
        );
        let has_no_nl_marker = h1
            .patch_bytes
            .windows(b"\\ No newline at end of file\n".len())
            .any(|w| w == b"\\ No newline at end of file\n");
        assert_eq!(has_no_nl_marker, no_nl, "{label} no-newline marker parity");
    }
}

#[test]
fn patcher_preserves_quoted_special_chinese_and_spaced_paths() {
    // 1. 含空格与中文的未引号路径（core.quotePath=false 输出形态）
    let chinese_path = "目录 含空格/测试 文件.txt";
    let raw_cn = format!(
        "diff --git a/{chinese_path} b/{chinese_path}\n--- a/{chinese_path}\n+++ b/{chinese_path}\n@@ -1,2 +1,2 @@\n-旧内容\n+新内容\n 保留行\n"
    );
    let built_cn = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: raw_cn.as_bytes(),
        target_repo_path: chinese_path,
        basis: DiffBasis::Staged,
        action: HunkAction::Unstage,
        hunk_index: 0,
        hunk_id: Some("hunk-0"),
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect("chinese spaced path should build");
    assert_eq!(
        built_cn.git_apply_args,
        vec!["--whitespace=nowarn", "--cached", "--reverse"]
    );
    let patch_text = String::from_utf8(built_cn.patch_bytes).expect("utf8 patch");
    assert!(patch_text.contains(&format!("diff --git a/{chinese_path} b/{chinese_path}\n")));
    assert!(patch_text.contains(&format!("--- a/{chinese_path}\n")));
    assert!(patch_text.contains(&format!("+++ b/{chinese_path}\n")));

    // 2. 含引号与反斜杠的 C-style 转义路径
    let tricky_path = "dir/quote\"name\\part.txt";
    let quoted_a = format_git_patch_path(b"a/", tricky_path.as_bytes());
    let quoted_b = format_git_patch_path(b"b/", tricky_path.as_bytes());
    let mut raw_tricky = Vec::new();
    raw_tricky.extend_from_slice(b"diff --git ");
    raw_tricky.extend_from_slice(&quoted_a);
    raw_tricky.push(b' ');
    raw_tricky.extend_from_slice(&quoted_b);
    raw_tricky.extend_from_slice(b"\n--- ");
    raw_tricky.extend_from_slice(&quoted_a);
    raw_tricky.extend_from_slice(b"\n+++ ");
    raw_tricky.extend_from_slice(&quoted_b);
    raw_tricky.extend_from_slice(b"\n@@ -1 +1 @@\n-alpha\n+beta\n");

    let built_tricky = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: &raw_tricky,
        target_repo_path: tricky_path,
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 0,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect("quoted special path should build");
    assert!(built_tricky
        .patch_bytes
        .windows(quoted_b.len())
        .any(|w| w == quoted_b.as_slice()));
}

#[test]
fn patcher_builds_untracked_file_diff_with_crlf_and_no_trailing_newline() {
    let raw_bytes = b"first\r\nsecond";
    let diff = build_untracked_file_unified_diff(b"sub/new file.txt", 0o100644, raw_bytes);
    let built = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: &diff,
        target_repo_path: "sub/new file.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 0,
        hunk_id: Some("hunk-0"),
        ignore_whitespace: false,
        is_untracked_file: true,
        is_intent_to_add: false,
    })
    .expect("untracked file stage patch must build");
    assert!(built
        .patch_bytes
        .windows(b"new file mode 100644\n".len())
        .any(|w| w == b"new file mode 100644\n"));
    assert!(built
        .patch_bytes
        .windows(b"+first\r\n+second\n\\ No newline at end of file\n".len())
        .any(|w| w == b"+first\r\n+second\n\\ No newline at end of file\n"));

    // 未跟踪文件禁止块级 Discard（避免绕过废纸篓）
    let err = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: &diff,
        target_repo_path: "sub/new file.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Discard,
        hunk_index: 0,
        hunk_id: Some("hunk-0"),
        ignore_whitespace: false,
        is_untracked_file: true,
        is_intent_to_add: false,
    })
    .expect_err("untracked hunk discard must be rejected");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert!(err.message.contains("废纸篓"));
}

#[test]
fn patcher_rejects_ignore_whitespace_illegal_actions_binary_mode_only_rename_and_oob() {
    let valid_raw = make_two_hunk_diff(b"\n", false);

    // 1. 忽略空白拒写
    let ws_err = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: &valid_raw,
        target_repo_path: "sample.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 0,
        hunk_id: None,
        ignore_whitespace: true,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("ignore whitespace must be rejected");
    assert_eq!(ws_err.code, AppErrorCode::InvalidInput);

    // 2. 非法基准 + 动作组合拒写
    for (basis, action) in [
        (DiffBasis::Unstaged, HunkAction::Unstage),
        (DiffBasis::Staged, HunkAction::Stage),
        (DiffBasis::Staged, HunkAction::Discard),
        (DiffBasis::Commit, HunkAction::Stage),
    ] {
        let err = build_single_hunk_patch(&HunkPatchBuildInput {
            raw_diff_bytes: &valid_raw,
            target_repo_path: "sample.txt",
            basis,
            action,
            hunk_index: 0,
            hunk_id: None,
            ignore_whitespace: false,
            is_untracked_file: false,
            is_intent_to_add: false,
        })
        .expect_err("illegal basis+action must be rejected");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }

    // 3. 越界 Hunk 索引拒写
    let oob_err = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: &valid_raw,
        target_repo_path: "sample.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 2,
        hunk_id: Some("hunk-2"),
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("out-of-bounds hunk index must fail");
    assert_eq!(oob_err.code, AppErrorCode::InvalidInput);

    // 4. 二进制文件拒写
    let binary_raw =
        b"diff --git a/bin.dat b/bin.dat\nindex 111..222 100644\nBinary files a/bin.dat and b/bin.dat differ\n";
    let bin_err = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: binary_raw,
        target_repo_path: "bin.dat",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 0,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("binary diff must fail");
    assert_eq!(bin_err.code, AppErrorCode::InvalidInput);
    assert!(bin_err.message.contains("二进制"));

    // 5. 纯模式变更拒写
    let mode_raw = b"diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n";
    let mode_err = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: mode_raw,
        target_repo_path: "run.sh",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 0,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("mode-only diff must fail");
    assert_eq!(mode_err.code, AppErrorCode::InvalidInput);
    assert!(mode_err.message.contains("权限"));

    // 6. 重命名（含纯重命名与带改动重命名）拒写
    let rename_raw = b"diff --git a/old.txt b/new.txt\nsimilarity index 85%\nrename from old.txt\nrename to new.txt\n--- a/old.txt\n+++ b/new.txt\n@@ -1 +1 @@\n-old\n+new\n";
    let rename_err = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: rename_raw,
        target_repo_path: "new.txt",
        basis: DiffBasis::Staged,
        action: HunkAction::Unstage,
        hunk_index: 0,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("rename diff must fail");
    assert_eq!(rename_err.code, AppErrorCode::InvalidInput);
    assert!(rename_err.message.contains("重命名"));

    // 7. 畸形 Hunk 计数不匹配拒写
    let malformed_raw =
        b"diff --git a/bad.txt b/bad.txt\n--- a/bad.txt\n+++ b/bad.txt\n@@ -1,3 +1,3 @@\n-only1\n+only1\n";
    let bad_err = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: malformed_raw,
        target_repo_path: "bad.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 0,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("malformed hunk line count must fail");
    assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
}

#[test]
fn patcher_recalculates_hunk_coordinates_for_forward_and_reverse_single_hunk_p0_01() {
    // 复审报告 P0-01 精确样例：前序未选块净增 10 行（+10），第 2 块原始头为 `@@ -27,7 +37,7 @@`
    let mut raw = Vec::new();
    raw.extend_from_slice(b"diff --git a/dup.txt b/dup.txt\n");
    raw.extend_from_slice(b"--- a/dup.txt\n");
    raw.extend_from_slice(b"+++ b/dup.txt\n");
    raw.extend_from_slice(b"@@ -1,3 +1,13 @@\n");
    raw.extend_from_slice(b" ctx1\n");
    for i in 1..=10 {
        raw.extend_from_slice(format!("+added-{i}\n").as_bytes());
    }
    raw.extend_from_slice(b" ctx2\n");
    raw.extend_from_slice(b" ctx3\n");
    raw.extend_from_slice(b"@@ -27,7 +37,7 @@ fn demo()\n");
    raw.extend_from_slice(b" repeat-1\n repeat-2\n repeat-3\n-target-old\n+target-new\n repeat-4\n repeat-5\n repeat-6\n");

    // 正向 Stage：目标文件未应用第 0 块，new_start 必须扣除 +10 得到 `@@ -27,7 +27,7 @@ fn demo()`
    let stage_patch = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: &raw,
        target_repo_path: "dup.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 1,
        hunk_id: Some("hunk-1"),
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect("forward stage patch should build");
    let stage_text = String::from_utf8(stage_patch.patch_bytes).expect("utf8");
    assert!(
        stage_text.contains("@@ -27,7 +27,7 @@ fn demo()\n"),
        "forward patch header must subtract prior +10 delta, got:\n{stage_text}"
    );

    // 反向 Unstage / Discard：目标文件包含第 0 块，old_start 必须加上 +10 得到 `@@ -37,7 +37,7 @@ fn demo()`
    for (basis, action) in [
        (DiffBasis::Staged, HunkAction::Unstage),
        (DiffBasis::Unstaged, HunkAction::Discard),
    ] {
        let rev_patch = build_single_hunk_patch(&HunkPatchBuildInput {
            raw_diff_bytes: &raw,
            target_repo_path: "dup.txt",
            basis,
            action,
            hunk_index: 1,
            hunk_id: Some("hunk-1"),
            ignore_whitespace: false,
            is_untracked_file: false,
            is_intent_to_add: false,
        })
        .expect("reverse patch should build");
        let rev_text = String::from_utf8(rev_patch.patch_bytes).expect("utf8");
        assert!(
            rev_text.contains("@@ -37,7 +37,7 @@ fn demo()\n"),
            "reverse patch header for {action:?} must add prior +10 delta, got:\n{rev_text}"
        );
    }

    // 前序未选块净删 5 行（-5）场景
    let mut raw_del = Vec::new();
    raw_del.extend_from_slice(b"diff --git a/del.txt b/del.txt\n");
    raw_del.extend_from_slice(b"--- a/del.txt\n");
    raw_del.extend_from_slice(b"+++ b/del.txt\n");
    raw_del.extend_from_slice(b"@@ -1,7 +1,2 @@\n");
    raw_del.extend_from_slice(b" keep1\n-d1\n-d2\n-d3\n-d4\n-d5\n keep2\n");
    raw_del.extend_from_slice(b"@@ -30,3 +25,3 @@\n");
    raw_del.extend_from_slice(b" a\n-old\n+new\n b\n");

    let stage_del = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: &raw_del,
        target_repo_path: "del.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 1,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect("forward stage with prior deletion");
    assert!(String::from_utf8(stage_del.patch_bytes)
        .unwrap()
        .contains("@@ -30,3 +30,3 @@\n"));

    let discard_del = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: &raw_del,
        target_repo_path: "del.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Discard,
        hunk_index: 1,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect("reverse discard with prior deletion");
    assert!(String::from_utf8(discard_del.patch_bytes)
        .unwrap()
        .contains("@@ -25,3 +25,3 @@\n"));
}

#[test]
fn patcher_rejects_dev_null_new_file_discard_and_zero_context_pure_insert_p0_02_p1_01() {
    // P0-02：即使 is_untracked_file=false（例如 git add -N 意图新增文件），原始侧为 /dev/null 的 Discard 也必须拒绝
    let ita_diff = b"diff --git a/ita.txt b/ita.txt\nnew file mode 100644\nindex 0000000..1111111\n--- /dev/null\n+++ b/ita.txt\n@@ -0,0 +1,2 @@\n+line1\n+line2\n";
    let err_dev_null = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: ita_diff,
        target_repo_path: "ita.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Discard,
        hunk_index: 0,
        hunk_id: Some("hunk-0"),
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("/dev/null new-file hunk discard must be rejected");
    assert_eq!(err_dev_null.code, AppErrorCode::InvalidInput);
    assert!(err_dev_null.message.contains("/dev/null"));

    let err_ita_flag = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: ita_diff,
        target_repo_path: "ita.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Discard,
        hunk_index: 0,
        hunk_id: Some("hunk-0"),
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: true,
    })
    .expect_err("ITA hunk discard must be rejected");
    assert_eq!(err_ita_flag.code, AppErrorCode::InvalidInput);

    // P1-01：零上下文纯插入（diff.context=0 场景）无法可靠定位，必须拒绝
    let zero_ctx_insert = b"diff --git a/ctx.txt b/ctx.txt\n--- a/ctx.txt\n+++ b/ctx.txt\n@@ -3,0 +4 @@\n+inserted\n";
    let err_zero_ctx = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: zero_ctx_insert,
        target_repo_path: "ctx.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 0,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("zero-context pure insert must be rejected");
    assert_eq!(err_zero_ctx.code, AppErrorCode::InvalidInput);
    assert!(err_zero_ctx.message.contains("零上下文"));

    // 零上下文纯删除的反向补丁同样拒绝
    let zero_ctx_del = b"diff --git a/ctx.txt b/ctx.txt\n--- a/ctx.txt\n+++ b/ctx.txt\n@@ -4 +3,0 @@\n-removed\n";
    let err_zero_ctx_rev = build_single_hunk_patch(&HunkPatchBuildInput {
        raw_diff_bytes: zero_ctx_del,
        target_repo_path: "ctx.txt",
        basis: DiffBasis::Unstaged,
        action: HunkAction::Discard,
        hunk_index: 0,
        hunk_id: None,
        ignore_whitespace: false,
        is_untracked_file: false,
        is_intent_to_add: false,
    })
    .expect_err("zero-context pure delete reverse must be rejected");
    assert_eq!(err_zero_ctx_rev.code, AppErrorCode::InvalidInput);
}
