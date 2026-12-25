//! Git 对象与 HEAD 树只读访问。

use super::{
    encode_repo_path_bytes, is_valid_oid_bytes, run_readonly_git, trim_ascii_bytes, GitRepoBinding,
    MAX_LFS_POINTER_BYTES, MAX_READONLY_DIFF_FILE_BYTES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::ffi::OsString;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TreeBlobEntry {
    pub(super) mode: u32,
    pub(super) oid: String,
}

/// 通过只读 `git ls-tree -r -z` 读取不可变 HEAD 提交树中的路径与对象 OID 映射（对象不可用时返回 `StaleState`）
pub(super) async fn read_head_tree_entries(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    head_oid: &str,
    path_spec: Option<&OsStr>,
    cancel: Option<&CancellationToken>,
) -> Result<BTreeMap<String, TreeBlobEntry>, AppError> {
    let mut args = vec![
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-z"),
        OsString::from(head_oid),
    ];
    if let Some(p) = path_spec {
        args.push(OsString::from("--"));
        args.push(p.to_os_string());
    }

    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "HEAD tree lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::stale_state(
            format!(
                "Fixed snapshot HEAD object '{head_oid}' is no longer readable: {}",
                output.sanitized_stderr()
            ),
            None,
            None,
            None,
        ));
    }

    parse_ls_tree_z(&output.stdout)
}

pub(super) fn parse_ls_tree_z(stdout: &[u8]) -> Result<BTreeMap<String, TreeBlobEntry>, AppError> {
    let mut map = BTreeMap::new();
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            return Err(AppError::git_error(
                "Malformed git ls-tree -z record: missing tab separator",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let meta_str = std::str::from_utf8(&record[..tab_pos]).map_err(|_| {
            AppError::git_error(
                "Malformed non-UTF-8 metadata in git ls-tree output",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let raw_path = &record[tab_pos + 1..];
        let mut parts = meta_str.split_ascii_whitespace();
        let (Some(mode_str), Some(obj_type), Some(oid_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if obj_type != "blob" && obj_type != "commit" {
            continue;
        }
        let Ok(mode) = u32::from_str_radix(mode_str, 8) else {
            continue;
        };
        if !is_valid_oid_bytes(oid_str.as_bytes()) {
            continue;
        }
        map.insert(
            encode_repo_path_bytes(raw_path),
            TreeBlobEntry {
                mode,
                oid: oid_str.to_ascii_lowercase(),
            },
        );
    }
    Ok(map)
}

/// 从不可变对象库读取固定快照中的单个 blob 字节（对象缺失或已清理时明确返回 `StaleState`）
pub(super) async fn read_git_blob_by_oid_for_fixed_snapshot(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    blob_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, AppError> {
    let size = read_git_object_size(runner, binding, blob_oid, cancel)
        .await?
        .ok_or_else(|| {
            AppError::stale_state(
                format!(
                    "Fixed snapshot blob object '{blob_oid}' is no longer available in git object store"
                ),
                None,
                None,
                None,
            )
        })?;

    if size > MAX_READONLY_DIFF_FILE_BYTES {
        return Err(AppError::invalid_input(format!(
            "Blob object '{blob_oid}' exceeds maximum readonly diff size limit ({size} bytes)"
        )));
    }

    let args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(blob_oid),
    ];
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Git blob read cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::stale_state(
            format!(
                "Fixed snapshot blob object '{blob_oid}' could not be read: {}",
                output.sanitized_stderr()
            ),
            None,
            None,
            None,
        ));
    }
    Ok(output.stdout)
}

/// 纯只读查询对象字节大小（对象不存在时返回 `Ok(None)`）
pub(super) async fn read_git_object_size(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Option<u64>, AppError> {
    read_git_object_size_os(runner, binding, OsStr::new(oid), cancel).await
}

/// 纯只读查询对象或 `HEAD:<path>` 规范的字节大小（独立参数 + `--no-optional-locks`，对象不存在时返回 `Ok(None)`）
pub(super) async fn read_git_object_size_os(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    object_spec: &OsStr,
    cancel: Option<&CancellationToken>,
) -> Result<Option<u64>, AppError> {
    let args = [
        OsString::from("cat-file"),
        OsString::from("-s"),
        object_spec.to_os_string(),
    ];
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Git object size check cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Ok(None);
    }
    let text = std::str::from_utf8(trim_ascii_bytes(&output.stdout)).ok();
    Ok(text.and_then(|s| s.parse::<u64>().ok()))
}

/// 严格读取已知存在 Git 对象的字节大小（用于树/Index 条目已确认存在但对象读取失败时返回结构化错误，绝不降级为缺侧）
pub(super) async fn read_git_object_size_strict(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    blob_oid: &str,
    side_label: &str,
    cancel: Option<&CancellationToken>,
) -> Result<u64, AppError> {
    let args = [
        OsString::from("cat-file"),
        OsString::from("-s"),
        OsString::from(blob_oid),
    ];
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Git object size check cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::git_error(
            format!(
                "Failed to read size of {side_label} Git object '{blob_oid}': {}",
                output.sanitized_stderr()
            ),
            output.status_code,
            Some(output.sanitized_stderr()),
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "git_object_read_failed",
            "side": side_label,
            "blobOid": blob_oid,
            "exitCode": output.status_code,
            "stderr": output.sanitized_stderr(),
        })));
    }
    let text = std::str::from_utf8(trim_ascii_bytes(&output.stdout)).map_err(|_| {
        AppError::git_error(
            format!("Malformed non-UTF-8 size output for {side_label} Git object '{blob_oid}'"),
            output.status_code,
            None,
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "git_object_read_failed",
            "side": side_label,
            "blobOid": blob_oid,
        }))
    })?;
    text.parse::<u64>().map_err(|_| {
        AppError::git_error(
            format!("Unparseable size '{text}' for {side_label} Git object '{blob_oid}'"),
            output.status_code,
            None,
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "git_object_read_failed",
            "side": side_label,
            "blobOid": blob_oid,
        }))
    })
}

/// 若对象大小不超过 LFS 指针最大体积（1024 字节），只读读取对象内容用于 LFS 指针识别
pub(super) async fn read_git_blob_prefix_if_small(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    blob_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Option<Vec<u8>>, AppError> {
    let Some(size) = read_git_object_size(runner, binding, blob_oid, cancel).await? else {
        return Ok(None);
    };
    if size == 0 || size > MAX_LFS_POINTER_BYTES {
        return Ok(None);
    }
    let args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(blob_oid),
    ];
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Git blob peek cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Ok(None);
    }
    Ok(Some(output.stdout))
}
