//! 只读 Git 命令的 Filter 故障识别与降级恢复。

use super::{
    check_cancelled, collect_all_filter_configs, discover_attributes_filters, run_readonly_git,
    FilterDriverConfig, GitRepoBinding, RawDiffBasis,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::CommandOutput;
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::sanitize_diagnostic;
use crate::ipc::AppError;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::time::Duration;

/// 精准 Filter 降级恢复的最大迭代轮数
pub(super) const MAX_FILTER_RECOVERY_ROUNDS: usize = 16;

/// 无法从 stderr 直接归因时允许逐驱动探测的最大候选数量
pub(super) const MAX_SINGLE_DRIVER_PROBE_CANDIDATES: usize = 8;

/// 精准从 stderr 识别真正失败的 filter 驱动名称（严格区分驱动名与外部命令串，绝不误伤正常 filter）
pub(super) fn identify_failing_filters_from_stderr(
    stderr: &str,
    configs: &BTreeMap<String, FilterDriverConfig>,
    attr_filters: &[String],
) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();

    // 1. 直接匹配 Git 输出的显式驱动名：`clean filter '<name>'` / `smudge filter '<name>'`（兼容带引号与无引号格式）
    for marker in [
        "clean filter '",
        "smudge filter '",
        "clean filter \"",
        "smudge filter \"",
    ] {
        let close_ch = if marker.ends_with('"') { '"' } else { '\'' };
        let mut cursor = stderr;
        while let Some(pos) = cursor.find(marker) {
            let after = &cursor[pos + marker.len()..];
            if let Some(end) = after.find(close_ch) {
                let candidate = after[..end].trim();
                if is_valid_filter_name(candidate) {
                    matched.insert(candidate.to_string());
                }
                cursor = &after[end + 1..];
            } else {
                break;
            }
        }
    }
    for marker in ["clean filter ", "smudge filter "] {
        let mut cursor = stderr;
        while let Some(pos) = cursor.find(marker) {
            let after = &cursor[pos + marker.len()..];
            let token = after.split_whitespace().next().unwrap_or("");
            let candidate = token.trim_matches(|ch| matches!(ch, '\'' | '"' | ':' | '.'));
            if is_valid_filter_name(candidate)
                && (configs.contains_key(candidate)
                    || attr_filters.iter().any(|name| name == candidate))
            {
                matched.insert(candidate.to_string());
            }
            cursor = after;
        }
    }

    // 2. 匹配显式配置键：`filter.<name>.clean` / `filter.<name>.smudge` / `filter.<name>.process`
    let mut cursor = stderr;
    while let Some(pos) = cursor.find("filter.") {
        let after = &cursor[pos + "filter.".len()..];
        let end = after
            .find(|ch: char| ch == '.' || ch.is_whitespace() || matches!(ch, '\'' | '"' | ':'))
            .unwrap_or(after.len());
        let candidate = &after[..end];
        if is_valid_filter_name(candidate) {
            matched.insert(candidate.to_string());
        }
        cursor = &after[end..];
    }

    // 3. 匹配 `external filter '<cmd>'`：将其中的命令串反查到对应的配置驱动名（绝不把命令名本身误当驱动名）
    for marker in ["external filter '", "external filter \""] {
        let close_ch = if marker.ends_with('"') { '"' } else { '\'' };
        let mut cur = stderr;
        while let Some(pos) = cur.find(marker) {
            let after = &cur[pos + marker.len()..];
            if let Some(end) = after.find(close_ch) {
                let failed_cmd = after[..end].trim();
                for (driver, cfg) in configs {
                    if cfg.matches_external_command(failed_cmd) {
                        matched.insert(driver.clone());
                    }
                }
                cur = &after[end + 1..];
            } else {
                break;
            }
        }
    }

    // 4. 在 stderr 全文中匹配非泛用命令名（如 `nonexistent-turret-broken-clean-99999: command not found`）
    for (driver, cfg) in configs {
        if cfg.matches_stderr_command_mention(stderr) {
            matched.insert(driver.clone());
        }
    }

    // 5. `git-lfs` 专项归因（仅映射到真实配置含 `git-lfs` 或显式命名为 `lfs` 的驱动）
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("git-lfs") || lower.contains("filter-process") {
        let mut found_lfs_cfg = false;
        for (driver, cfg) in configs {
            if cfg
                .commands()
                .any(|c| c.to_ascii_lowercase().contains("git-lfs"))
            {
                matched.insert(driver.clone());
                found_lfs_cfg = true;
            }
        }
        if !found_lfs_cfg
            && (configs.contains_key("lfs") || attr_filters.iter().any(|name| name == "lfs"))
            && lower.contains("lfs")
        {
            matched.insert("lfs".to_string());
        }
    }

    matched
}

pub(super) struct FilterRecoveredOutput {
    pub(super) output: CommandOutput,
    pub(super) used_fallback: bool,
    pub(super) overridden_filters: BTreeSet<String>,
    pub(super) reason: Option<String>,
}

/// 带精准 Filter 驱动归因与迭代最小集合降级恢复的只读 Git 执行器（绝不误覆盖正常工作的 filter 驱动）
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_readonly_git_with_filter_recovery(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    binding: &GitRepoBinding,
    subcommand_args: &[OsString],
    initial_attr_filters: &[String],
    path_spec: Option<&OsStr>,
    basis: RawDiffBasis,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
    cmd_label: &str,
) -> Result<FilterRecoveredOutput, AppError> {
    let canonical_worktree_root = &binding.worktree_root;
    let first_output =
        run_readonly_git(runner, binding, &[], subcommand_args, cancel, timeout).await?;

    if first_output.cancelled {
        return Err(AppError::cancelled(
            None,
            format!("{cmd_label} cancelled"),
            None,
            None,
        ));
    }

    if first_output.success {
        return Ok(FilterRecoveredOutput {
            output: first_output,
            used_fallback: false,
            overridden_filters: BTreeSet::new(),
            reason: None,
        });
    }

    let first_stderr = first_output.stderr_lossy();
    if first_output.timed_out || is_non_filter_fatal_error(&first_stderr) {
        return Err(first_output.to_git_error(
            &format!(
                "{cmd_label} failed in {}",
                canonical_worktree_root.display()
            ),
            None,
        ));
    }

    let configs = collect_all_filter_configs(runner, paths, binding, cancel).await;
    let mut known_attr_filters: Vec<String> = initial_attr_filters.to_vec();
    let mut current_stderr = first_stderr.clone();
    let mut current_output = first_output;
    let mut overridden_filters: BTreeSet<String> = BTreeSet::new();

    let initial_identified =
        identify_failing_filters_from_stderr(&current_stderr, &configs, &known_attr_filters);
    if !is_filter_related_error(&current_stderr) && initial_identified.is_empty() {
        return Err(current_output.to_git_error(
            &format!(
                "{cmd_label} failed in {}",
                canonical_worktree_root.display()
            ),
            None,
        ));
    }

    let mut attributes_loaded = !known_attr_filters.is_empty();
    let reason_text = {
        let trimmed = sanitize_diagnostic(first_stderr.trim());
        if trimmed.is_empty() {
            format!(
                "Primary {cmd_label} failed with exit code {:?}; retried with targeted readonly passthrough filters",
                current_output.status_code
            )
        } else {
            trimmed
        }
    };

    for _round in 0..MAX_FILTER_RECOVERY_ROUNDS {
        check_cancelled(cancel, &format!("{cmd_label} fallback cancelled"))?;

        let mut newly_identified: Vec<String> =
            identify_failing_filters_from_stderr(&current_stderr, &configs, &known_attr_filters)
                .into_iter()
                .filter(|name| !overridden_filters.contains(name))
                .collect();

        if newly_identified.is_empty() && !attributes_loaded {
            if let Ok(found) =
                discover_attributes_filters(runner, paths, binding, basis, path_spec, cancel).await
            {
                known_attr_filters = found;
            }
            attributes_loaded = true;
            newly_identified = identify_failing_filters_from_stderr(
                &current_stderr,
                &configs,
                &known_attr_filters,
            )
            .into_iter()
            .filter(|name| !overridden_filters.contains(name))
            .collect();
        }

        if !newly_identified.is_empty() {
            overridden_filters.extend(newly_identified);
            let override_configs = build_filter_passthrough_configs(&overridden_filters);
            let retry_output = run_readonly_git(
                runner,
                binding,
                &override_configs,
                subcommand_args,
                cancel,
                timeout,
            )
            .await?;

            if retry_output.cancelled {
                return Err(AppError::cancelled(
                    None,
                    format!("{cmd_label} fallback cancelled"),
                    None,
                    None,
                ));
            }
            if retry_output.success {
                return Ok(FilterRecoveredOutput {
                    output: retry_output,
                    used_fallback: true,
                    overridden_filters,
                    reason: Some(reason_text),
                });
            }

            let next_stderr = retry_output.stderr_lossy();
            if retry_output.timed_out || is_non_filter_fatal_error(&next_stderr) {
                return Err(retry_output.to_git_error(
                    &format!(
                        "{cmd_label} failed even with targeted readonly filter fallback in {}",
                        canonical_worktree_root.display()
                    ),
                    None,
                ));
            }

            current_stderr = next_stderr;
            current_output = retry_output;
            continue;
        }

        if !is_filter_related_error(&current_stderr) {
            break;
        }

        match probe_single_failing_filter(
            runner,
            binding,
            subcommand_args,
            &overridden_filters,
            &current_stderr,
            &known_attr_filters,
            &configs,
            cancel,
            timeout,
        )
        .await?
        {
            Some(ProbeFilterResult::Succeeded { driver, output }) => {
                overridden_filters.insert(driver);
                return Ok(FilterRecoveredOutput {
                    output,
                    used_fallback: true,
                    overridden_filters,
                    reason: Some(reason_text),
                });
            }
            Some(ProbeFilterResult::Narrowed {
                driver,
                next_output,
            }) => {
                overridden_filters.insert(driver);
                current_stderr = next_output.stderr_lossy();
                current_output = next_output;
            }
            None => break,
        }
    }

    Err(current_output.to_git_error(
        &format!(
            "{cmd_label} failed even with targeted readonly filter fallback in {}",
            canonical_worktree_root.display()
        ),
        None,
    ))
}

pub(super) enum ProbeFilterResult {
    Succeeded {
        driver: String,
        output: CommandOutput,
    },
    Narrowed {
        driver: String,
        next_output: CommandOutput,
    },
}

/// 当 stderr 无法直接解析失败驱动名时，按最小集合原则逐个试探尚未覆盖的候选驱动，精准锁定真正导致失败的驱动
#[allow(clippy::too_many_arguments)]
pub(super) async fn probe_single_failing_filter(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    subcommand_args: &[OsString],
    already_overridden: &BTreeSet<String>,
    baseline_stderr: &str,
    attr_filters: &[String],
    configs: &BTreeMap<String, FilterDriverConfig>,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<Option<ProbeFilterResult>, AppError> {
    let mut candidates: Vec<String> = Vec::new();
    for name in attr_filters {
        if !already_overridden.contains(name) && !candidates.contains(name) {
            candidates.push(name.clone());
        }
    }
    for (name, cfg) in configs {
        if cfg.required && !already_overridden.contains(name) && !candidates.contains(name) {
            candidates.push(name.clone());
        }
    }
    for name in configs.keys() {
        if !already_overridden.contains(name) && !candidates.contains(name) {
            candidates.push(name.clone());
        }
    }

    if candidates.is_empty() || candidates.len() > MAX_SINGLE_DRIVER_PROBE_CANDIDATES {
        return Ok(None);
    }

    for cand in candidates {
        check_cancelled(cancel, "Filter driver probe cancelled")?;
        let mut trial = already_overridden.clone();
        trial.insert(cand.clone());
        let trial_configs = build_filter_passthrough_configs(&trial);
        let out = run_readonly_git(
            runner,
            binding,
            &trial_configs,
            subcommand_args,
            cancel,
            timeout,
        )
        .await?;
        if out.cancelled {
            return Err(AppError::cancelled(
                None,
                "Filter driver probe cancelled",
                None,
                None,
            ));
        }
        if out.success {
            return Ok(Some(ProbeFilterResult::Succeeded {
                driver: cand,
                output: out,
            }));
        }
        let trial_stderr = out.stderr_lossy();
        if trial_stderr != baseline_stderr {
            return Ok(Some(ProbeFilterResult::Narrowed {
                driver: cand,
                next_output: out,
            }));
        }
    }

    Ok(None)
}

pub(super) fn is_valid_filter_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\0')
        && !name.contains('=')
        && !name.chars().any(char::is_whitespace)
}

/// 为每个确认失败的 filter 生成纯只读直通覆写参数（同时清空 `process` 防止长驻 filter 覆盖 `clean`/`smudge`）
pub(super) fn build_filter_passthrough_configs(filters: &BTreeSet<String>) -> Vec<OsString> {
    let mut args = Vec::with_capacity(filters.len() * 8);
    for name in filters {
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("filter.{name}.clean=cat")));
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("filter.{name}.smudge=cat")));
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("filter.{name}.process=")));
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("filter.{name}.required=false")));
    }
    args
}

pub(super) fn is_filter_related_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("external filter")
        || lower.contains("clean filter")
        || lower.contains("smudge filter")
        || lower.contains("filter-process")
        || lower.contains("git-lfs")
        || lower.contains("filter '")
        || lower.contains("filter \"")
        || (lower.contains("filter") && (lower.contains("failed") || lower.contains("error")))
}

pub(super) fn is_non_filter_fatal_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("not a git repository")
        || lower.contains("bad revision")
        || lower.contains("ambiguous argument")
        || lower.contains("unknown revision")
}
