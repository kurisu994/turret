//! 波次 11C.4 · M1.1 b 轨端到端后端验收集成测试目标（b01–b07 + 并发多窗不串流）
//!
//! 独立集成测试入口，通过 `#[path = "cases/b.rs"] mod b;` 注册全部 M1.1 b 轨正式用例，
//! 并内置清单完整性与静态红线自检，杜绝零匹配、漏测或非法宏/平台条件编译回归。

#[path = "cases/b.rs"]
mod b;
mod support;

use std::collections::BTreeSet;

const CASES_B_SOURCE: &str = include_str!("cases/b.rs");

/// 从测试源码提取全部 `#[test]` 标注的函数名（与 `acceptance.rs` 保持一致的清单校验策略）
fn collect_rust_test_fn_names(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut pending_test = false;

    for raw_line in source.lines() {
        let code_line = raw_line.split("//").next().unwrap_or("").trim();
        if code_line.is_empty() {
            continue;
        }
        if code_line == "#[test]" || code_line.starts_with("#[test]") {
            pending_test = true;
            continue;
        }
        if pending_test {
            if code_line.starts_with("#[") {
                continue;
            }
            if let Some(rest) = code_line
                .strip_prefix("fn ")
                .or_else(|| code_line.strip_prefix("pub fn "))
                .or_else(|| code_line.strip_prefix("async fn "))
            {
                let fn_name = rest
                    .split(|ch: char| ch == '(' || ch == '<' || ch.is_whitespace())
                    .next()
                    .unwrap_or("")
                    .trim();
                if !fn_name.is_empty() {
                    names.push(fn_name.to_string());
                }
                pending_test = false;
            }
        }
    }

    names
}

#[test]
fn wave_11c_manifest_integrity_and_policy_guard() {
    let test_fns = collect_rust_test_fn_names(CASES_B_SOURCE);
    assert!(
        !test_fns.is_empty(),
        "cases/b.rs must define executable #[test] functions"
    );

    let mut unique_names = BTreeSet::new();
    for name in &test_fns {
        assert!(
            unique_names.insert(name.clone()),
            "duplicate #[test] function name detected in cases/b.rs: {name}"
        );
    }

    // 校验 b01..=b09 每个 ID 严格存在 1 条正式验收用例，无缺失或重复
    let required_b_ids: Vec<String> = (1..=9).map(|n| format!("b{n:02}")).collect();
    for id in &required_b_ids {
        let prefix = format!("{id}_");
        let matched: Vec<&String> = test_fns
            .iter()
            .filter(|name| name.starts_with(&prefix))
            .collect();
        assert_eq!(
            matched.len(),
            1,
            "expected exactly 1 acceptance test for {id} in cases/b.rs, found {matched:?}"
        );
    }

    let discovered_b_ids: BTreeSet<String> = test_fns
        .iter()
        .filter_map(|name| {
            let bytes = name.as_bytes();
            if bytes.len() >= 4
                && bytes[0] == b'b'
                && bytes[1].is_ascii_digit()
                && bytes[2].is_ascii_digit()
                && bytes[3] == b'_'
            {
                Some(name[..3].to_string())
            } else {
                None
            }
        })
        .collect();
    let expected_b_id_set: BTreeSet<String> = required_b_ids.into_iter().collect();
    assert_eq!(
        discovered_b_ids, expected_b_id_set,
        "bXX test IDs in cases/b.rs must exactly match b01..=b09 without gaps or extras"
    );

    // 校验并发多窗不串流专项用例已注册
    let concurrent_matches: Vec<&String> = test_fns
        .iter()
        .filter(|name| name.starts_with("concurrent_multi_window_no_stream_cross_talk"))
        .collect();
    assert_eq!(
        concurrent_matches.len(),
        1,
        "expected exactly 1 concurrent multi-window isolation test in cases/b.rs"
    );

    // 校验 11C R2 全部后端回归用例均已精确注册且无遗漏或重复
    let required_r2_regressions = [
        "regression_11c_r2_p0_01_ignore_file_overwrite_guard",
        "regression_11c_r2_p0_02_force_delete_expected_oid_and_worktree_guard",
        "regression_11c_r2_p0_03_dual_writable_remotes_push_remote_priority",
        "regression_11c_r2_p1_01_heterogeneous_upstream_pull_no_args",
        "regression_11c_r2_p1_02_ambiguous_same_name_branch_and_tag",
        "regression_11c_r2_p1_03_merge_respects_repo_merge_ff_config",
        "regression_11c_r2_p1_04_post_checkout_hook_failure_and_refresh_recovery_block",
        "regression_11c_r2_p1_06_p1_08_native_menu_branch_actions_and_cross_repo_pre_cancel_isolation",
        "regression_11c_r2_p1_15_fetch_success_with_existing_merge_conflict",
        "regression_11c_r2_p2_01_p1_10_trace2_non_hook_pre_push_counterexample_and_env_isolation",
    ];
    for expected_name in required_r2_regressions {
        let matched: Vec<&String> = test_fns
            .iter()
            .filter(|name| name.as_str() == expected_name)
            .collect();
        assert_eq!(
            matched.len(),
            1,
            "expected exactly 1 R2 regression test '{expected_name}' in cases/b.rs, found {matched:?}"
        );
    }

    let expected_total = 9 + 1 + required_r2_regressions.len();
    assert_eq!(
        test_fns.len(),
        expected_total,
        "cases/b.rs test manifest must contain exactly {expected_total} tests (b01..=b09 + concurrent_multi_window_no_stream_cross_talk + {} R2 regressions), found: {test_fns:?}",
        required_r2_regressions.len()
    );

    // 静态红线守卫：严禁 Tokio 宏与平台条件编译分支
    for forbidden in [
        "tokio::select!",
        "tokio::join!",
        "tokio::try_join!",
        "#[tokio::test]",
        "target_os",
    ] {
        assert!(
            !CASES_B_SOURCE.contains(forbidden),
            "cases/b.rs must not contain forbidden token '{forbidden}'"
        );
    }
}
