//! Hard Reset 干净转换文件（text / text=auto / eol / core.autocrlf / clean filter / Git LFS / working-tree-encoding / ident）只读校验子模块
//! （W3A-R4-P1-03 / W3A-R5-P1-02 / W3A-R6-P0-04）：
//! - 当快照认定干净的已跟踪普通文件其工作区原始字节与 Index blob OID 不一致时，不再凭手写 CRLF 折叠或 `git check-attr` 文本状态字符串
//!   （如将合法具名过滤器 `filter=set` / `unset` / `unspecified` 误判为属性状态，或对 `text=auto` 含独立 CR 的二进制内容错误放行）提前截断或放行；
//! - 统一以纯只读 `git --no-optional-locks hash-object --path=<rel> -- <rel>`（严禁 `-w`，零对象库与索引写入）执行 Git 原生完整 clean 转换管线，
//!   以实际转换后的 blob OID 严格匹配 Index 作为最终放行依据，并紧接着复核独立工作区原始字节指纹与写前冻结指纹相等；
//! - 通过后继续保留独立原始字节指纹参与 `pre_spawn_check` 零 `.await` 复核，任何真实修改或未生效转换均 fail-closed 拒绝。

use super::wave3a_support::is_valid_hex_oid;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader::{self, WorktreeTargetFingerprint};
use crate::ipc::AppError;
use crate::platform;
use crate::repo_manager::WriteContext;
use std::ffi::OsString;
use std::path::Path;

/// 构造 `git hash-object` 的 `--path=<git_rel_path>` 参数（保持原始正斜杠相对路径且支持非 UTF-8 字节）
fn build_hash_object_path_arg(raw_path: &[u8], rel_os: &OsString) -> OsString {
    if let Ok(utf8_rel) = std::str::from_utf8(raw_path) {
        return OsString::from(format!("--path={utf8_rel}"));
    }
    let mut arg = OsString::from("--path=");
    arg.push(rel_os);
    arg
}

/// 通过 Git 原生完整 clean 转换管线（`git --no-optional-locks hash-object --path=<rel> -- <rel>`，无 `-w`）
/// 核验工作区普通文件经实际转换后的 blob OID 是否严格匹配 Index `expected_blob_oid`，
/// 并在核验后复核独立工作区原始字节指纹未发生外部漂移（W3A-R4-P1-03 / W3A-R5-P1-02 / W3A-R6-P0-04）
pub(super) async fn verify_clean_filtered_worktree_file_matches_index(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_path: &[u8],
    rel_path: &Path,
    expected_blob_oid: &str,
    expected_raw_fp: &WorktreeTargetFingerprint,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    let Ok(rel_buf) = platform::path_buf_from_raw_bytes(raw_path) else {
        return Ok(false);
    };
    let rel_os = rel_buf.into_os_string();

    // 1. 纯只读执行 `git --no-optional-locks hash-object --path=<rel> -- <rel>`（严禁 `-w`，零写入对象库与索引），
    //    让 Git 按仓库真实生效的 filter / working-tree-encoding / text / text=auto / eol / core.autocrlf / ident 给出权威 blob OID
    let path_flag = build_hash_object_path_arg(raw_path, &rel_os);
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("hash-object"),
        path_flag,
        OsString::from("--"),
        rel_os,
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "按 Git clean 转换语义校验工作区文件已取消",
            None,
            None,
        ));
    }
    if out.timed_out || out.stream_drain_timed_out || !out.success {
        return Ok(false);
    }

    let cleaned_oid = out.stdout_lossy().trim().to_ascii_lowercase();
    if !is_valid_hex_oid(&cleaned_oid) || !cleaned_oid.eq_ignore_ascii_case(expected_blob_oid) {
        return Ok(false);
    }

    // 2. 核对执行 `hash-object` 前后工作区原始字节指纹完全一致，将 clean 校验结论与冻结原始字节指纹严格绑定
    let wt_root = ctx.worktree_root.clone();
    let rel_owned = rel_path.to_path_buf();
    let cancel_opt = ctx.cancel.clone();
    let post_fp = tokio::task::spawn_blocking(move || {
        reader::probe_worktree_target_fingerprint_cancellable(
            &wt_root,
            &rel_owned,
            cancel_opt.as_ref(),
        )
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待复核过滤文件原始字节指纹失败: {err}")))??;

    Ok(reader::is_worktree_fingerprint_verifiable(&post_fp, false) && &post_fp == expected_raw_fp)
}
