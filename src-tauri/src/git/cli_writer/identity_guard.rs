//! 单仓身份配置写入成功后的归属核验守卫（NARROW2-P0-01）。
//! 仅证明本次成功写入严格归属于目标键，防止把外部非目标字段编辑或 `config.worktree` 意外变化
//! 接纳为下一字段基线；本模块不接管失败回滚，也不声称覆盖所有执行期竞态。

use super::*;

/// 成功写入后通过守卫核验的目标身份与版本，供后续字段继续沿用的唯一新基线。
pub(super) struct VerifiedPostWriteTarget {
    pub(super) target: VerifiedLocalConfigTarget,
    pub(super) version: String,
}

/// 构造写后归属漂移的结构化错误（沿用既有 `post_commit_external_config_drift` 诊断族）。
fn make_post_write_ownership_drift_error(
    ctx: &WriteContext,
    key: RepoIdentityGitConfigKey,
    drift_scope: &str,
    pre_write_version: &str,
    before_version: &str,
    after_version: &str,
) -> AppError {
    AppError::stale_state(
        format!(
            "配置键 '{}' 写入完成后检测到本地配置存在本次写入之外的漂移（{drift_scope}），已中止后续字段写入",
            key.as_str()
        ),
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "post_commit_external_config_drift",
        "driftScope": drift_scope,
        "gitConfigKey": key.as_str(),
        "preWriteConfigVersion": pre_write_version,
        "beforeConfigVersion": before_version,
        "afterConfigVersion": after_version,
    }))
    .sanitize()
}

/// 成功写入后核验完整原始词条归属与钉住目标身份：
/// - 以调用方写后已钉住的 `(post_target, post_version)` 为读前锚点，在采集当前 `--local --null --list`
///   原始词条后再次读取钉住目标身份与版本，要求两者完全一致；
/// - 通过 `verify_config_mutation_owned_by_this_write` 核对完整词条集合仅目标键按请求变化；
/// - `common_dir`/`git_dir` 底层身份及 `config.worktree` 身份与内容摘要必须与写前预期一致。
///
/// 任一项无法证明即返回错误，由调用方保留“已真实写入但写后复核失败”事实并停止后续字段。
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_identity_write_ownership_after_success(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    pinned: &PinnedLocalConfigSession,
    ctx: &WriteContext,
    key: RepoIdentityGitConfigKey,
    value_to_set: Option<&str>,
    expected_target: &VerifiedLocalConfigTarget,
    expected_version: &str,
    post_target: &VerifiedLocalConfigTarget,
    post_version: &str,
    prev_raw_entries: &[Vec<u8>],
) -> Result<VerifiedPostWriteTarget, AppError> {
    if post_target.common_dir_identity != expected_target.common_dir_identity
        || post_target.git_dir_identity != expected_target.git_dir_identity
    {
        return Err(make_post_write_ownership_drift_error(
            ctx,
            key,
            "config_dir_identity",
            expected_version,
            post_version,
            post_version,
        ));
    }
    if post_target.worktree_config_identity != expected_target.worktree_config_identity
        || post_target.worktree_config_sha256 != expected_target.worktree_config_sha256
    {
        return Err(make_post_write_ownership_drift_error(
            ctx,
            key,
            "config_worktree",
            expected_version,
            post_version,
            post_version,
        ));
    }

    let cur_raw_entries = capture_local_config_raw_entries_async(runner, target).await?;
    let (after_target, after_version) =
        pinned.verify_after_exec_with_version_sync(Some(&ctx.operation_id), key, true)?;

    if post_target != &after_target || post_version != after_version {
        return Err(make_post_write_ownership_drift_error(
            ctx,
            key,
            "anchored_read",
            expected_version,
            post_version,
            &after_version,
        ));
    }

    if !verify_config_mutation_owned_by_this_write(
        prev_raw_entries,
        &cur_raw_entries,
        key,
        value_to_set,
    ) {
        return Err(make_post_write_ownership_drift_error(
            ctx,
            key,
            "local_config_entries",
            expected_version,
            post_version,
            &after_version,
        ));
    }

    Ok(VerifiedPostWriteTarget {
        target: after_target,
        version: after_version,
    })
}
