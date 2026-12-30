//! Hunk 局部写入前的 Git 内容转换往返无损性校验与可取消流式临时副本 I/O（P0-R5-01 / P1-R5-08 / P1-R5-09）

use super::commands::{build_readonly_git_command, path_for_git_env};
use super::{
    open_regular_worktree_file_safely, run_readonly_git_checked, GitRepoBinding,
    ValidatedRepoPath, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::{CancellationToken, EnvFixState, ProcessRunner};
use crate::git::cli_writer::run_command_with_stdin_file;
use crate::ipc::AppError;
use crate::platform::ExclusiveTempDir;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;

/// 流式读写与比对固定缓冲区大小（64 KiB，解除整文件 16 MiB 内存上限，P1-R5-09）
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// 将字节切片按 64 KiB 分块写入目标文件，并在每块写入前检查取消信号（P1-R4-08）
pub(super) fn write_bytes_chunked_cancellable(
    path: &Path,
    bytes: &[u8],
    cancel: Option<&CancellationToken>,
    label: &str,
) -> Result<(), AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("写入临时校验文件 '{label}' 已取消"),
            None,
            None,
        ));
    }
    let mut file = crate::platform::create_private_file_new(path)
        .map_err(|err| AppError::io_error(format!("创建临时校验文件 '{label}' 失败: {err}")))?;
    for chunk in bytes.chunks(STREAM_CHUNK_BYTES) {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("写入临时校验文件 '{label}' 已取消"),
                None,
                None,
            ));
        }
        file.write_all(chunk)
            .map_err(|err| AppError::io_error(format!("写入临时校验文件 '{label}' 失败: {err}")))?;
    }
    Ok(())
}

/// 将已打开源常规文件按 64 KiB 分块流式复制到目标路径，每块检查取消并校验总长度（无 16 MiB 整文件上限，P1-R5-09）
fn copy_open_file_streaming_cancellable(
    src: &mut fs::File,
    expected_len: u64,
    dst_path: &Path,
    cancel: Option<&CancellationToken>,
    label: &str,
) -> Result<u64, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("流式复制校验文件 '{label}' 已取消"),
            None,
            None,
        ));
    }
    let mut dst = crate::platform::create_private_file_new(dst_path)
        .map_err(|err| AppError::io_error(format!("创建转换校验临时文件 '{label}' 失败: {err}")))?;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut copied: u64 = 0;

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("流式复制校验文件 '{label}' 已取消"),
                None,
                None,
            ));
        }
        match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                dst.write_all(&buf[..n]).map_err(|err| {
                    AppError::io_error(format!("写入转换校验临时文件 '{label}' 失败: {err}"))
                })?;
                copied = copied.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "读取源文件 '{label}' 进行转换往返校验失败: {err}"
                )));
            }
        }
    }

    if copied != expected_len {
        return Err(AppError::stale_state(
            format!(
                "目标文件 '{label}' 在转换往返校验复制期间体积发生变化（预期 {expected_len} 字节，实际 {copied} 字节），请刷新后重试"
            ),
            None,
            None,
            None,
        ));
    }
    Ok(copied)
}

/// 按 64 KiB 分块流式逐字节比对两个常规文件是否完全一致（无整文件内存上限，支持读取中取消，P0-R5-01 / P1-R5-09）
fn files_equal_streaming_cancellable(
    left_path: &Path,
    right_path: &Path,
    cancel: Option<&CancellationToken>,
    label: &str,
) -> Result<bool, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("流式比对转换往返结果 '{label}' 已取消"),
            None,
            None,
        ));
    }
    let left_meta = fs::symlink_metadata(left_path).map_err(|err| {
        AppError::io_error(format!("读取原始校验文件 '{label}' 元数据失败: {err}"))
    })?;
    let right_meta = match fs::symlink_metadata(right_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "读取往返检出文件 '{label}' 元数据失败: {err}"
            )));
        }
    };
    if !left_meta.file_type().is_file()
        || right_meta.file_type().is_symlink()
        || !right_meta.file_type().is_file()
    {
        return Ok(false);
    }
    if left_meta.len() != right_meta.len() {
        return Ok(false);
    }

    let mut left_file = fs::File::open(left_path).map_err(|err| {
        AppError::io_error(format!("打开原始校验文件 '{label}' 失败: {err}"))
    })?;
    let mut right_file = fs::File::open(right_path).map_err(|err| {
        AppError::io_error(format!("打开往返检出文件 '{label}' 失败: {err}"))
    })?;

    let mut left_buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut right_buf = vec![0u8; STREAM_CHUNK_BYTES];

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("流式比对转换往返结果 '{label}' 已取消"),
                None,
                None,
            ));
        }
        let n_left = read_full_or_eof(&mut left_file, &mut left_buf).map_err(|err| {
            AppError::io_error(format!("流式读取原始校验文件 '{label}' 失败: {err}"))
        })?;
        let n_right = read_full_or_eof(&mut right_file, &mut right_buf).map_err(|err| {
            AppError::io_error(format!("流式读取往返检出文件 '{label}' 失败: {err}"))
        })?;
        if n_left != n_right || left_buf[..n_left] != right_buf[..n_right] {
            return Ok(false);
        }
        if n_left == 0 {
            return Ok(true);
        }
    }
}

fn read_full_or_eof(file: &mut fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

/// 将字节切片中的 CRLF (`\r\n`) 归一化为 LF (`\n`)
pub(super) fn normalize_crlf_to_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TextAttrValue {
    Unspecified,
    Unset,
    Set,
    Auto,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EolAttrValue {
    Unspecified,
    Lf,
    Crlf,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CrlfAttrValue {
    Unspecified,
    Unset,
    Set,
    Input,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AutoCrlfConfig {
    FalseOrUnset,
    True,
    Input,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CoreEolConfig {
    NativeOrUnset,
    Lf,
    Crlf,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedConversionAttrs {
    /// 已明确命中的非行尾自定义转换属性（如 `filter=lfs`、`ident`、`working-tree-encoding=UTF-16`）
    unsupported_custom: Option<String>,
    /// `git check-attr --all` 中显式出现空名称过滤属性（`filter=`），须核查 `[filter ""]` 驱动且不得短路绕过检查（P0-R6-01）
    explicit_empty_filter: bool,
    /// `git check-attr --all` 中显式出现字面 `filter=unspecified`（普通未设置 `filter` 的文件不会出现在 `--all` 中，P1-R6-02）
    explicit_unspecified_filter: bool,
    /// `git check-attr --all` 中出现 `filter` 值为 `unset`（可能为 `-filter` 或字面 `filter=unset`），须结合真实字节校验消歧（P1-R6-02）
    ambiguous_unset_filter: bool,
    text: TextAttrValue,
    eol: EolAttrValue,
    crlf: CrlfAttrValue,
}

/// 解析 `git check-attr --all -z -- <path>` 输出的全部转换属性（精确区分未设置、`-filter`、字面 `filter=unspecified`、`filter=unset` 与空名称 `filter=`，P0-R5-01 / P0-R6-01 / P1-R6-02）
fn parse_conversion_attrs(stdout: &[u8]) -> ParsedConversionAttrs {
    let mut unsupported_custom: Option<String> = None;
    let mut explicit_empty_filter = false;
    let mut explicit_unspecified_filter = false;
    let mut ambiguous_unset_filter = false;
    let mut text = TextAttrValue::Unspecified;
    let mut eol = EolAttrValue::Unspecified;
    let mut crlf = CrlfAttrValue::Unspecified;

    let parts: Vec<&[u8]> = stdout.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx + 2 < parts.len() {
        let attr = parts[idx + 1];
        let value = parts[idx + 2];
        idx += 3;
        match attr {
            b"filter" => {
                if value.is_empty() {
                    explicit_empty_filter = true;
                } else if value == b"unset" {
                    ambiguous_unset_filter = true;
                } else if value == b"unspecified" {
                    explicit_unspecified_filter = true;
                } else {
                    let val_str = String::from_utf8_lossy(value);
                    unsupported_custom.get_or_insert_with(|| format!("filter={val_str}"));
                }
            }
            b"ident" => {
                if value == b"set" {
                    unsupported_custom.get_or_insert_with(|| "ident".to_string());
                }
            }
            b"working-tree-encoding" => {
                if !value.is_empty() && value != b"unspecified" && value != b"unset" {
                    let val_str = String::from_utf8_lossy(value);
                    unsupported_custom
                        .get_or_insert_with(|| format!("working-tree-encoding={val_str}"));
                }
            }
            b"text" => {
                text = if value == b"unset" {
                    TextAttrValue::Unset
                } else if value == b"set" {
                    TextAttrValue::Set
                } else if value == b"auto" {
                    TextAttrValue::Auto
                } else if value == b"unspecified" || value.is_empty() {
                    TextAttrValue::Unspecified
                } else {
                    TextAttrValue::Other(String::from_utf8_lossy(value).into_owned())
                };
            }
            b"eol" => {
                eol = if value.is_empty() || value == b"unspecified" || value == b"unset" {
                    EolAttrValue::Unspecified
                } else if value == b"lf" {
                    EolAttrValue::Lf
                } else if value == b"crlf" {
                    EolAttrValue::Crlf
                } else {
                    EolAttrValue::Other(String::from_utf8_lossy(value).into_owned())
                };
            }
            b"crlf" => {
                crlf = if value.is_empty() || value == b"unspecified" {
                    CrlfAttrValue::Unspecified
                } else if value == b"unset" {
                    CrlfAttrValue::Unset
                } else if value == b"set" {
                    CrlfAttrValue::Set
                } else if value == b"input" {
                    CrlfAttrValue::Input
                } else {
                    CrlfAttrValue::Other(String::from_utf8_lossy(value).into_owned())
                };
            }
            _ => {}
        }
    }

    ParsedConversionAttrs {
        unsupported_custom,
        explicit_empty_filter,
        explicit_unspecified_filter,
        ambiguous_unset_filter,
        text,
        eol,
        crlf,
    }
}

/// 解析 `git config --null --get-regexp ^filter\.` 输出，检查是否定义了指定子节名（区分大小写，含空名称子节 `filter..clean`）的过滤驱动配置项（`clean` / `smudge` / `process` / `required`，P0-R5-01 / P0-R6-01）
fn config_defines_filter_driver(config_null_stdout: &[u8], driver_name: &str) -> bool {
    let expected_subsection = driver_name.as_bytes();
    for rec in config_null_stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        // `--null` 输出格式为 `<key>\n<value>\0`（无值布尔键可不含 `\n`）
        let key_bytes = match rec.iter().position(|&b| b == b'\n') {
            Some(pos) => &rec[..pos],
            None => rec,
        };
        let Some(first_dot) = key_bytes.iter().position(|&b| b == b'.') else {
            continue;
        };
        let Some(last_dot) = key_bytes.iter().rposition(|&b| b == b'.') else {
            continue;
        };
        // 至少包含两个 `.` 才存在子节名；`filter..clean` 中 `last_dot == first_dot + 1` 表示空名称子节 `""`
        if last_dot <= first_dot {
            continue;
        }
        let section = &key_bytes[..first_dot];
        let subsection = &key_bytes[first_dot + 1..last_dot];
        let var_name = &key_bytes[last_dot + 1..];
        if section.eq_ignore_ascii_case(b"filter")
            && subsection == expected_subsection
            && (var_name.eq_ignore_ascii_case(b"clean")
                || var_name.eq_ignore_ascii_case(b"smudge")
                || var_name.eq_ignore_ascii_case(b"process")
                || var_name.eq_ignore_ascii_case(b"required"))
        {
            return true;
        }
    }
    false
}

/// 查询当前仓库生效的 Git 配置中是否定义了指定名称的自定义过滤驱动（消除 `filter=unset` / `filter=unspecified` 歧义，P0-R5-01）
pub(super) async fn has_configured_filter_driver(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    driver_name: &str,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    let args = [
        OsString::from("config"),
        OsString::from("--null"),
        OsString::from("--get-regexp"),
        OsString::from(r"^filter\."),
    ];
    let out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "查询仓库 filter 过滤驱动配置已取消",
    )
    .await?;
    if out.success {
        Ok(config_defines_filter_driver(&out.stdout, driver_name))
    } else if out.status_code == Some(1) {
        Ok(false)
    } else {
        Err(AppError::git_error(
            "查询仓库 filter 过滤驱动配置失败，无法排除自定义过滤器风险",
            out.status_code,
            Some(String::from_utf8_lossy(&out.stderr).into_owned()),
            None,
            None,
            None,
        ))
    }
}

async fn query_git_config_lowercase(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    key: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Option<String>, AppError> {
    let args = [
        OsString::from("config"),
        OsString::from("--get"),
        OsString::from(key),
    ];
    let out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
        &format!("查询仓库 {key} 配置已取消"),
    )
    .await?;
    if out.success {
        let val = String::from_utf8_lossy(&out.stdout)
            .trim()
            .to_ascii_lowercase();
        Ok(Some(val))
    } else if out.status_code == Some(1) {
        Ok(None)
    } else {
        Err(AppError::git_error(
            format!("查询仓库 {key} 配置失败，无法确认单块 Discard 行尾转换安全性"),
            out.status_code,
            Some(String::from_utf8_lossy(&out.stderr).into_owned()),
            None,
            None,
            None,
        ))
    }
}

/// 完整解析 `core.autocrlf`：单独识别 `input`，其余全部委托 `git config --type=bool` 精准兼容 `0`/`no`/`off`/`false`/`1`/`yes`/`on`/`true` 等合法 Git 布尔值（P1-R5-08）
async fn query_autocrlf_config(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    cancel: Option<&CancellationToken>,
) -> Result<AutoCrlfConfig, AppError> {
    let raw_opt = query_git_config_lowercase(runner, binding, "core.autocrlf", cancel).await?;
    let Some(raw) = raw_opt else {
        return Ok(AutoCrlfConfig::FalseOrUnset);
    };
    if raw == "input" {
        return Ok(AutoCrlfConfig::Input);
    }

    let bool_args = [
        OsString::from("config"),
        OsString::from("--type=bool"),
        OsString::from("--get"),
        OsString::from("core.autocrlf"),
    ];
    let bool_out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &bool_args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "解析仓库 core.autocrlf 布尔配置已取消",
    )
    .await?;
    if bool_out.success {
        match String::from_utf8_lossy(&bool_out.stdout).trim() {
            "true" => Ok(AutoCrlfConfig::True),
            "false" => Ok(AutoCrlfConfig::FalseOrUnset),
            _ => Ok(AutoCrlfConfig::Other(raw)),
        }
    } else if bool_out.status_code == Some(1) {
        Ok(AutoCrlfConfig::FalseOrUnset)
    } else {
        Ok(AutoCrlfConfig::Other(raw))
    }
}

/// 严格遵循 D0 隔离约束，精准探测目标路径的 `filter` 属性究竟是真正 `-filter`（无过滤驱动）还是字面 `filter=unset`（会激活 `filter.unset.*` 驱动，P0-R7-01）：
/// - 在隔离临时目录内构造 1 字节 ASCII LF 探针文件与空 Hook 目录，执行只读 `git hash-object --path=<path>`（不带 `-w`，绝不写对象库）；
/// - 命令行显式覆写 `-c filter.unset.required=true -c filter.unset.clean= -c filter.unset.process=` 屏蔽仓库本地任何 `filter.unset.*` 脚本，绝不执行用户/仓库自定义过滤命令；
/// - 若目标实际为 `-filter`，Git 不会查找名为 `unset` 的驱动，探针必然成功并返回 `Ok(false)`；
/// - 若目标实际为字面 `filter=unset`，Git 必然因必需驱动命令为空而失败并返回 `Ok(true)`（其他异常同样 fail-closed 视为激活）。
pub(super) async fn probe_literal_filter_unset_active(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    os_path_spec: &OsStr,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            "探测 filter=unset 与 -filter 语义消歧已取消",
            None,
            None,
        ));
    }
    let cancel_prep = cancel.cloned();
    let (tmp_dir, probe_path, empty_hooks_dir) = tokio::task::spawn_blocking(move || {
        let dir = ExclusiveTempDir::new("turret-filter-unset-probe").map_err(|err| {
            AppError::io_error(format!("创建 filter=unset 消歧探针临时目录失败: {err}"))
        })?;
        let empty_hooks = dir.path().join("empty-hooks");
        fs::create_dir_all(&empty_hooks).map_err(|err| {
            AppError::io_error(format!("创建 filter=unset 探针空 Hook 目录失败: {err}"))
        })?;
        let _ = crate::platform::set_private_dir_permissions(&empty_hooks);
        let probe = dir.path().join("probe.bin");
        write_bytes_chunked_cancellable(&probe, b"x\n", cancel_prep.as_ref(), "probe.bin")?;
        Ok::<_, AppError>((dir, probe, empty_hooks))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备 filter=unset 消歧探针任务失败: {err}")))??;

    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));
    let mut path_flag = OsString::from("--path=");
    path_flag.push(os_path_spec);

    let extra_global = [
        OsString::from("-c"),
        hooks_kv,
        OsString::from("-c"),
        OsString::from("core.autocrlf=false"),
        OsString::from("-c"),
        OsString::from("core.safecrlf=false"),
        OsString::from("-c"),
        OsString::from("filter.unset.required=true"),
        OsString::from("-c"),
        OsString::from("filter.unset.clean="),
        OsString::from("-c"),
        OsString::from("filter.unset.process="),
    ];
    let sub_args = [
        OsString::from("hash-object"),
        path_flag,
        OsString::from("--"),
        path_for_git_env(&probe_path),
    ];
    let mut cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        &extra_global,
        &sub_args,
    )?;
    if runner.is_d0_isolated() {
        cmd.env_remove("SSH_AUTH_SOCK");
        cmd.env_remove("GPG_AGENT_INFO");
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GCM_INTERACTIVE", "never");
        cmd.env("GIT_ASKPASS", "");
        cmd.env("SSH_ASKPASS", "");
        cmd.env("SSH_ASKPASS_REQUIRE", "never");
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    let out = runner
        .run_command(cmd, cancel, Some(READONLY_GIT_TIMEOUT))
        .await;
    drop(tmp_dir);
    let out = out?;
    if out.cancelled {
        return Err(AppError::cancelled(
            None,
            "探测 filter=unset 与 -filter 语义消歧已取消",
            None,
            None,
        ));
    }
    // 仅当只读探针明确成功（exit 0）时确认 `-filter` 未激活 `"unset"` 驱动；
    // 任何失败（如 `clean filter 'unset' failed`）一律 fail-closed 判定激活了字面 `filter=unset`
    Ok(!out.success)
}

/// 收集工作区中已缺失、但在真实 Index 中存在（stage 0 常规文件）的祖先 `.gitattributes` 条目 `(mode, oid, raw_path)`，
/// 供隔离索引回退加载，保证与真实 Git 的属性查找语义一致（P1-R7-03）
pub(crate) async fn collect_missing_worktree_index_gitattributes(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    rel_path: &Path,
    empty_hooks_dir: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<(u32, String, Vec<u8>)>, AppError> {
    let wt = binding.worktree_root.clone();
    let rel = rel_path.to_path_buf();
    let missing_attr_paths: Vec<OsString> = tokio::task::spawn_blocking(move || {
        use std::path::{Component, PathBuf};
        let case_sensitive = crate::platform::is_dir_case_sensitive(&wt);
        let components: Vec<&OsStr> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(seg) => Some(seg),
                _ => None,
            })
            .collect();
        let mut ancestor_dirs: Vec<PathBuf> = vec![PathBuf::new()];
        let mut cur = PathBuf::new();
        for seg in components.iter().take(components.len().saturating_sub(1)) {
            cur.push(seg);
            ancestor_dirs.push(cur.clone());
        }
        let mut missing = Vec::new();
        for rel_dir in ancestor_dirs {
            let rel_attr = if rel_dir.as_os_str().is_empty() {
                PathBuf::from(".gitattributes")
            } else {
                rel_dir.join(".gitattributes")
            };
            // 若目标文件本身就是该 `.gitattributes`，跳过以避免覆盖自身（P1-R7-02）
            let same_as_target = rel_attr == rel
                || (!case_sensitive
                    && rel_attr
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&rel.to_string_lossy()));
            if same_as_target {
                continue;
            }
            let full_attr = wt.join(&rel_attr);
            match fs::symlink_metadata(&full_attr) {
                Ok(_) => {}
                Err(err)
                    if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
                {
                    let mut spec = OsString::new();
                    for (i, comp) in rel_attr.components().enumerate() {
                        if let Component::Normal(seg) = comp {
                            if i > 0 {
                                spec.push("/");
                            }
                            spec.push(seg);
                        }
                    }
                    if !spec.is_empty() {
                        missing.push(spec);
                    }
                }
                Err(_) => {}
            }
        }
        missing
    })
    .await
    .map_err(|err| AppError::internal_error(format!("扫描缺失祖先 .gitattributes 任务失败: {err}")))?;

    if missing_attr_paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(empty_hooks_dir));
    let extra_global = [OsString::from("-c"), hooks_kv];
    let mut sub_args = vec![
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
        OsString::from("--"),
    ];
    sub_args.extend(missing_attr_paths);

    let out = run_readonly_git_checked(
        runner,
        binding,
        &extra_global,
        &sub_args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "查询 Index 回退祖先 .gitattributes 条目已取消",
    )
    .await?;
    if !out.success {
        return Err(AppError::git_error(
            "查询 Index 中的祖先 .gitattributes 条目失败，无法确保隔离属性解析与真实 Git 一致",
            out.status_code,
            Some(String::from_utf8_lossy(&out.stderr).into_owned()),
            None,
            None,
            None,
        ));
    }

    let mut entries = Vec::new();
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let header = std::str::from_utf8(&rec[..tab_pos]).unwrap_or("");
        let mut fields = header.split_ascii_whitespace();
        let (Some(mode_s), Some(oid_s), Some(stage_s)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if stage_s != "0" {
            continue;
        }
        let Ok(mode) = u32::from_str_radix(mode_s, 8) else {
            continue;
        };
        if mode != 0o100644 && mode != 0o100755 {
            continue;
        }
        entries.push((mode, oid_s.to_ascii_lowercase(), rec[tab_pos + 1..].to_vec()));
    }
    Ok(entries)
}

/// 仅查询目标路径的 `check-attr --all -z` 原始输出（同时覆盖全部显式属性与空名称 `filter=`，用于预检与启动写入前复核属性未漂移，P0-R5-01 / P0-R6-01 / P1-R6-02）
pub(super) async fn read_tracked_discard_conversion_attrs_raw(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    os_path_spec: &OsStr,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, AppError> {
    let attr_args = [
        OsString::from("check-attr"),
        OsString::from("--all"),
        OsString::from("-z"),
        OsString::from("--"),
        os_path_spec.to_os_string(),
    ];
    let attr_out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &attr_args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "检查已跟踪文件 Git 转换属性已取消",
    )
    .await?;
    if !attr_out.success {
        return Err(AppError::invalid_input(
            "无法检测目标已跟踪文件的 Git 属性转换规则，为防止单块 Discard 改写未选内容已拒绝局部撤销",
        ));
    }
    Ok(attr_out.stdout)
}

/// 在独立隔离临时对象库与临时索引中执行真实 Git `clean`（`hash-object -w`）+ `smudge`（`checkout-index --prefix`），
/// 并以 64 KiB 流式逐字节核验往返结果与原工作区文件严格字节一致（零用户 `.git` 写入、零 16 MiB 上限、全流程支持取消，P0-R5-01 / P1-R5-09）
async fn verify_real_git_clean_smudge_roundtrip_streaming(
    runner: &ProcessRunner,
    env_state: &EnvFixState,
    binding: &GitRepoBinding,
    validated: &ValidatedRepoPath,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    let wt_owned = binding.worktree_root.clone();
    let rel_owned = validated.rel_path.clone();
    let cancel_copy = cancel.cloned();

    // 1. 经安全非跟随句柄流式复制当前工作区文件至隔离临时目录（无 16 MiB 上限）
    let prepared = tokio::task::spawn_blocking(move || {
        let Some(mut opened) = open_regular_worktree_file_safely(&wt_owned, &rel_owned, true)?
        else {
            return Ok::<Option<(ExclusiveTempDir, u32)>, AppError>(None);
        };
        let orig_len = opened.opened_meta.len();
        let orig_mode = if crate::platform::is_git_executable_mode(&opened.opened_meta) {
            0o100755u32
        } else {
            0o100644u32
        };
        let tmp_dir = ExclusiveTempDir::new("turret-tracked-discard-rt").map_err(|err| {
            AppError::io_error(format!("创建转换往返校验临时目录失败: {err}"))
        })?;
        fs::create_dir_all(tmp_dir.path().join("objects")).map_err(|err| {
            AppError::io_error(format!("创建转换校验隔离对象目录失败: {err}"))
        })?;
        fs::create_dir_all(tmp_dir.path().join("out")).map_err(|err| {
            AppError::io_error(format!("创建转换校验检出目录失败: {err}"))
        })?;
        let empty_hooks = tmp_dir.path().join("empty-hooks");
        fs::create_dir_all(&empty_hooks).map_err(|err| {
            AppError::io_error(format!("创建转换校验空 Hook 隔离目录失败: {err}"))
        })?;
        let _ = crate::platform::set_private_dir_permissions(&empty_hooks);
        let orig_path = tmp_dir.path().join("orig.bin");
        let label = rel_owned.to_string_lossy();
        copy_open_file_streaming_cancellable(
            &mut opened.file,
            orig_len,
            &orig_path,
            cancel_copy.as_ref(),
            &label,
        )?;
        Ok(Some((tmp_dir, orig_mode)))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待转换往返副本准备任务失败: {err}")))??;

    let Some((tmp_dir, orig_mode)) = prepared else {
        return Ok(());
    };

    let tmp_root = tmp_dir.path().to_path_buf();
    let orig_path = tmp_root.join("orig.bin");
    let iso_objects_dir = tmp_root.join("objects");
    let iso_index_file = tmp_root.join("index");
    let out_dir = tmp_root.join("out");
    let empty_hooks_dir = tmp_root.join("empty-hooks");
    let real_objects_dir = binding.common_dir.join("objects");

    // P0-R6-03 / P0-R6-04：彻底禁用 Split Index（避免污染或清理真实仓库 `.git/sharedindex.*`）、
    // 禁用全部外部/本地 Hook（`core.hooksPath` 指向隔离空目录，绝不执行 `post-index-change` 等 Hook）并屏蔽其它有副作用配置
    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));
    let isolated_safe_global_args = vec![
        OsString::from("-c"),
        OsString::from("core.splitIndex=false"),
        OsString::from("-c"),
        hooks_kv,
        OsString::from("-c"),
        OsString::from("core.untrackedCache=false"),
        OsString::from("-c"),
        OsString::from("feature.manyFiles=false"),
        OsString::from("-c"),
        OsString::from("index.manyFiles=false"),
        OsString::from("-c"),
        OsString::from("index.skipHash=false"),
        OsString::from("-c"),
        OsString::from("core.askPass="),
        OsString::from("-c"),
        OsString::from("credential.helper="),
        OsString::from("-c"),
        OsString::from("core.sshCommand=ssh -o BatchMode=yes"),
    ];
    let d0_isolated = runner.is_d0_isolated();

    let apply_isolated_storage_envs = |cmd: &mut std::process::Command| {
        cmd.env("GIT_OBJECT_DIRECTORY", path_for_git_env(&iso_objects_dir));
        cmd.env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            path_for_git_env(&real_objects_dir),
        );
        cmd.env("GIT_INDEX_FILE", path_for_git_env(&iso_index_file));
        if d0_isolated {
            cmd.env_remove("SSH_AUTH_SOCK");
            cmd.env_remove("GPG_AGENT_INFO");
            cmd.env("GIT_TERMINAL_PROMPT", "0");
            cmd.env("GCM_INTERACTIVE", "never");
            cmd.env("GIT_ASKPASS", "");
            cmd.env("SSH_ASKPASS", "");
            cmd.env("SSH_ASKPASS_REQUIRE", "never");
            cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
    };

    // 1.5 P1-R7-03：若工作区缺失任意祖先 `.gitattributes` 但在真实 Index 中存在，先将其写入独立临时索引 `iso_index_file`，
    // 使后续隔离 clean (`hash-object`) 与 smudge (`checkout-index`) 与真实 Git 属性回退语义完全一致
    let fallback_index_attrs = collect_missing_worktree_index_gitattributes(
        runner,
        binding,
        &validated.rel_path,
        &empty_hooks_dir,
        cancel,
    )
    .await?;
    if !fallback_index_attrs.is_empty() {
        let mut pre_index_bytes = Vec::new();
        for (attr_mode, attr_oid, attr_raw_path) in &fallback_index_attrs {
            let ms = format!("{attr_mode:06o}");
            pre_index_bytes.extend_from_slice(ms.as_bytes());
            pre_index_bytes.push(b' ');
            pre_index_bytes.extend_from_slice(attr_oid.as_bytes());
            pre_index_bytes.push(b'\t');
            pre_index_bytes.extend_from_slice(attr_raw_path);
            pre_index_bytes.push(0);
        }
        let pre_idx_path = tmp_root.join("pre-attr-index-info.nul");
        let pre_idx_path_c = pre_idx_path.clone();
        let cancel_pre = cancel.cloned();
        let pre_stdin = tokio::task::spawn_blocking(move || {
            write_bytes_chunked_cancellable(
                &pre_idx_path_c,
                &pre_index_bytes,
                cancel_pre.as_ref(),
                "pre-attr-index-info.nul",
            )?;
            fs::File::open(&pre_idx_path_c).map_err(|err| {
                AppError::io_error(format!("打开祖先属性索引输入文件失败: {err}"))
            })
        })
        .await
        .map_err(|err| AppError::internal_error(format!("准备祖先属性索引输入任务失败: {err}")))??;

        let pre_update_args = [
            OsString::from("update-index"),
            OsString::from("--add"),
            OsString::from("-z"),
            OsString::from("--index-info"),
        ];
        let mut pre_update_cmd = build_readonly_git_command(
            runner,
            &binding.worktree_root,
            Some(binding),
            &isolated_safe_global_args,
            &pre_update_args,
        )?;
        apply_isolated_storage_envs(&mut pre_update_cmd);
        let pre_out = run_command_with_stdin_file(
            env_state,
            pre_update_cmd,
            pre_stdin,
            cancel,
            Some(READONLY_GIT_TIMEOUT),
        )
        .await?;
        if pre_out.cancelled {
            return Err(AppError::cancelled(
                None,
                "写入隔离转换校验祖先属性索引已取消",
                None,
                None,
            ));
        }
        if !pre_out.success {
            let stderr = String::from_utf8_lossy(&pre_out.stderr);
            return Err(AppError::invalid_input(format!(
                "向隔离转换校验索引加载祖先 .gitattributes 失败，已拒绝单块 Discard: {}",
                stderr.trim()
            )));
        }
    }

    // 2. Step A（clean）：关闭 zlib 压缩加速大文件，`hash-object -w` 仅写入独立临时 `iso_objects_dir`，绝不修改用户仓库 `.git`
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            "校验已跟踪文件 Git clean 转换已取消",
            None,
            None,
        ));
    }
    let mut path_flag = OsString::from("--path=");
    path_flag.push(validated.os_path_spec.as_os_str());
    let mut clean_extra_global = isolated_safe_global_args.clone();
    clean_extra_global.extend([
        OsString::from("-c"),
        OsString::from("core.compression=0"),
        OsString::from("-c"),
        OsString::from("core.looseCompression=0"),
    ]);
    let clean_sub_args = [
        OsString::from("hash-object"),
        OsString::from("-w"),
        path_flag,
        OsString::from("--"),
        path_for_git_env(&orig_path),
    ];
    let mut clean_cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        &clean_extra_global,
        &clean_sub_args,
    )?;
    apply_isolated_storage_envs(&mut clean_cmd);
    let clean_out = runner
        .run_command(clean_cmd, cancel, Some(READONLY_GIT_TIMEOUT))
        .await?;
    if clean_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "校验已跟踪文件 Git clean 转换已取消",
            None,
            None,
        ));
    }
    if !clean_out.success {
        let stderr = String::from_utf8_lossy(&clean_out.stderr);
        return Err(AppError::invalid_input(format!(
            "已跟踪文件在按 Git 转换/安全行尾规则执行 clean 校验时被拒绝，无法安全执行单块 Discard: {}",
            stderr.trim()
        )));
    }
    let clean_oid = String::from_utf8_lossy(&clean_out.stdout)
        .trim()
        .to_ascii_lowercase();
    if clean_oid.len() < 40 || !clean_oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_input(
            "无法解析已跟踪文件 clean 对象摘要，为确保未选内容安全已拒绝单块 Discard",
        ));
    }

    // 3. Step B（写入独立临时索引）：通过 `-z --index-info` 无损支持含空格、反斜杠、换行与非 UTF-8 字节的路径
    let index_info_path = tmp_root.join("index-info.nul");
    let mode_str = format!("{orig_mode:06o}");
    let mut index_info_bytes =
        Vec::with_capacity(mode_str.len() + 1 + clean_oid.len() + 1 + validated.raw_bytes.len() + 1);
    index_info_bytes.extend_from_slice(mode_str.as_bytes());
    index_info_bytes.push(b' ');
    index_info_bytes.extend_from_slice(clean_oid.as_bytes());
    index_info_bytes.push(b'\t');
    index_info_bytes.extend_from_slice(&validated.raw_bytes);
    index_info_bytes.push(0);

    let index_info_path_c = index_info_path.clone();
    let cancel_idx = cancel.cloned();
    let index_stdin = tokio::task::spawn_blocking(move || {
        write_bytes_chunked_cancellable(
            &index_info_path_c,
            &index_info_bytes,
            cancel_idx.as_ref(),
            "index-info.nul",
        )?;
        fs::File::open(&index_info_path_c).map_err(|err| {
            AppError::io_error(format!("打开临时索引输入文件失败: {err}"))
        })
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备临时索引输入任务失败: {err}")))??;

    let update_args = [
        OsString::from("update-index"),
        OsString::from("--add"),
        OsString::from("-z"),
        OsString::from("--index-info"),
    ];
    let mut update_cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        &isolated_safe_global_args,
        &update_args,
    )?;
    apply_isolated_storage_envs(&mut update_cmd);
    let update_out = run_command_with_stdin_file(
        env_state,
        update_cmd,
        index_stdin,
        cancel,
        Some(READONLY_GIT_TIMEOUT),
    )
    .await?;
    if update_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "写入隔离转换校验索引已取消",
            None,
            None,
        ));
    }
    if !update_out.success {
        let stderr = String::from_utf8_lossy(&update_out.stderr);
        return Err(AppError::invalid_input(format!(
            "构造转换往返校验临时索引失败，为保护未选内容已拒绝单块 Discard: {}",
            stderr.trim()
        )));
    }

    // 4. Step C（smudge）：按真实仓库 `.gitattributes` 与配置检出到独立临时目录 `out/`，绝不写入用户工作区
    let checkout_list_path = tmp_root.join("checkout.nul");
    let mut checkout_stdin_bytes = Vec::with_capacity(validated.raw_bytes.len() + 1);
    checkout_stdin_bytes.extend_from_slice(&validated.raw_bytes);
    checkout_stdin_bytes.push(0);

    let checkout_list_path_c = checkout_list_path.clone();
    let cancel_co = cancel.cloned();
    let checkout_stdin = tokio::task::spawn_blocking(move || {
        write_bytes_chunked_cancellable(
            &checkout_list_path_c,
            &checkout_stdin_bytes,
            cancel_co.as_ref(),
            "checkout.nul",
        )?;
        fs::File::open(&checkout_list_path_c).map_err(|err| {
            AppError::io_error(format!("打开临时检出清单文件失败: {err}"))
        })
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备临时检出清单任务失败: {err}")))??;

    let mut prefix_flag = OsString::from("--prefix=");
    prefix_flag.push(path_for_git_env(&out_dir));
    prefix_flag.push("/");

    let checkout_args = [
        OsString::from("checkout-index"),
        prefix_flag,
        OsString::from("-z"),
        OsString::from("--stdin"),
    ];
    let mut checkout_cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        &isolated_safe_global_args,
        &checkout_args,
    )?;
    apply_isolated_storage_envs(&mut checkout_cmd);
    let checkout_out = run_command_with_stdin_file(
        env_state,
        checkout_cmd,
        checkout_stdin,
        cancel,
        Some(READONLY_GIT_TIMEOUT),
    )
    .await?;
    if checkout_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "执行转换往返 smudge 校验已取消",
            None,
            None,
        ));
    }
    if !checkout_out.success {
        let stderr = String::from_utf8_lossy(&checkout_out.stderr);
        return Err(AppError::invalid_input(format!(
            "执行 Git smudge 写回校验失败，无法证明单块 Discard 转换往返无损，已拒绝局部撤销: {}",
            stderr.trim()
        )));
    }

    // 5. Step D：64 KiB 流式逐字节比对 `orig.bin` 与 `out/<rel_path>`，严格证明 `smudge(clean(orig)) == orig`
    let smudged_path = out_dir.join(&validated.rel_path);
    let label_cmp = validated.rel_path.to_string_lossy().into_owned();
    let cancel_cmp = cancel.cloned();
    let is_byte_identical = tokio::task::spawn_blocking(move || {
        let eq = files_equal_streaming_cancellable(
            &orig_path,
            &smudged_path,
            cancel_cmp.as_ref(),
            &label_cmp,
        );
        // 在阻塞线程内清理隔离临时目录，避免大文件删除阻塞异步执行器
        drop(tmp_dir);
        eq
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待转换往返字节比对任务失败: {err}")))??;

    if !is_byte_identical {
        return Err(AppError::invalid_input(
            "检测到 Git 对该文件执行 clean/smudge 转换往返后的结果与工作区原始字节不一致（例如命中自定义过滤器、旧式 crlf=input、混合行尾或 text eol=crlf 下的 \\r\\r\\n 失真），为防止单块 Discard 改写或删除未选内容已拒绝局部撤销，请改用文件级恢复或手动编辑",
        ));
    }

    Ok(())
}

/// 核验已跟踪文本文件执行单块 Discard 时整文件转换往返严格无损，
/// 防止自定义过滤器（含 `filter=unset`/`filter=unspecified` 同名驱动歧义）、`ident`、`working-tree-encoding`、
/// 旧式 `crlf=input` 或有损 EOL 往返（含 `text eol=crlf` 下 `\r\r\n`）永久删除或改写未选中的本地内容，
/// 并支持大文件流式验证与合法 `core.autocrlf` 布尔配置（P0-R5-01 / P1-R5-08 / P1-R5-09）
pub(super) async fn verify_tracked_discard_conversion_roundtrip_safe(
    runner: &ProcessRunner,
    env_state: &EnvFixState,
    binding: &GitRepoBinding,
    validated: &ValidatedRepoPath,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, AppError> {
    let check_attr_raw = read_tracked_discard_conversion_attrs_raw(
        runner,
        binding,
        validated.os_path_spec.as_os_str(),
        cancel,
    )
    .await?;
    let parsed = parse_conversion_attrs(&check_attr_raw);

    // 1. 任何明确命中的自定义 filter / ident / working-tree-encoding 直接拒绝
    if let Some(hit_attr) = parsed.unsupported_custom {
        return Err(AppError::invalid_input(format!(
            "已跟踪文件命中了自定义 Git 转换属性（{hit_attr}），执行单块 Discard 时整文件过滤器往返转换可能永久删除或改写未选内容，已拒绝局部撤销，请改用文件级恢复或手动编辑"
        )));
    }

    // 2. P0-R6-01：完整处理空名称过滤属性（`filter=`）与空名称过滤驱动（`[filter ""]`），绝不绕过转换检查
    let mut force_roundtrip_check = false;
    if parsed.explicit_empty_filter {
        if has_configured_filter_driver(runner, binding, "", cancel).await? {
            return Err(AppError::invalid_input(
                "已跟踪文件配置了空名称过滤属性（filter=）且仓库定义了空名称过滤驱动（[filter \"\"]），执行单块 Discard 时整文件过滤器可能删除或改写未选内容，已拒绝局部撤销，请改用文件级恢复或手动编辑",
            ));
        }
        force_roundtrip_check = true;
    }

    // 3. P1-R6-02 / P0-R7-01：基于 `git check-attr --all` 与无副作用只读探针精确区分未设置 `filter`、`-filter`、字面 `filter=unspecified` 与字面 `filter=unset`：
    //    - 普通未配置 `filter` 的文件不会出现在 `--all` 输出中，绝不被其他路径的 `filter.unspecified.*` 误拒；
    //    - 显式 `filter=unspecified` 且定义了 `filter.unspecified.*` 时直接拒绝；
    //    - `-filter` 与字面 `filter=unset` 在 `--all` 中均输出 `unset`：若仓库定义了 `filter.unset.*`，
    //      使用零副作用探针（屏蔽仓库自定义脚本）精确区分：
    //      * 若确认为字面 `filter=unset`，同其他自定义过滤器一样直接安全拒绝且不改动原文件（杜绝改写行映射导致未选内容丢失）；
    //      * 若确认为真正 `-filter`，不误拒，继续正常流程。
    if parsed.explicit_unspecified_filter {
        if has_configured_filter_driver(runner, binding, "unspecified", cancel).await? {
            return Err(AppError::invalid_input(
                "已跟踪文件显式配置了 filter=unspecified 且仓库定义了同名过滤驱动（filter.unspecified.*），执行单块 Discard 时可能改写或删除未选内容，已拒绝局部撤销，请改用文件级恢复或手动编辑",
            ));
        }
        force_roundtrip_check = true;
    }
    if parsed.ambiguous_unset_filter
        && has_configured_filter_driver(runner, binding, "unset", cancel).await?
    {
        if probe_literal_filter_unset_active(
            runner,
            binding,
            validated.os_path_spec.as_os_str(),
            cancel,
        )
        .await?
        {
            return Err(AppError::invalid_input(
                "已跟踪文件显式配置了字面属性 filter=unset 且仓库定义了同名过滤驱动（filter.unset.*），过滤器可能改变行坐标映射并导致未选内容丢失，已拒绝局部撤销并完整保留原文件，请改用文件级恢复或手动编辑",
            ));
        }
    }

    if let TextAttrValue::Other(ref unknown_text) = parsed.text {
        return Err(AppError::invalid_input(format!(
            "已跟踪文件配置了无法识别的 text 属性（text={unknown_text}），无法证明单块 Discard 转换往返保真，已拒绝局部撤销"
        )));
    }
    if let EolAttrValue::Other(ref unknown_eol) = parsed.eol {
        return Err(AppError::invalid_input(format!(
            "已跟踪文件配置了无法识别的 eol 属性（eol={unknown_eol}），无法证明单块 Discard 转换往返保真，已拒绝局部撤销"
        )));
    }
    if let CrlfAttrValue::Other(ref unknown_crlf) = parsed.crlf {
        return Err(AppError::invalid_input(format!(
            "已跟踪文件配置了无法识别的旧式 crlf 属性（crlf={unknown_crlf}），无法证明单块 Discard 转换往返保真，已拒绝局部撤销"
        )));
    }

    // 4. 查询 core.autocrlf（P1-R5-08：兼容全部合法 Git 布尔写法 0/no/off/false/1/yes/on/true 与 input）及 core.eol
    let autocrlf = query_autocrlf_config(runner, binding, cancel).await?;
    if let AutoCrlfConfig::Other(ref unknown_ac) = autocrlf {
        return Err(AppError::invalid_input(format!(
            "仓库 core.autocrlf 配置（{unknown_ac}）无法识别，无法证明单块 Discard 转换往返保真，已拒绝局部撤销"
        )));
    }

    let core_eol = match query_git_config_lowercase(runner, binding, "core.eol", cancel)
        .await?
        .as_deref()
    {
        None | Some("native") => CoreEolConfig::NativeOrUnset,
        Some("lf") => CoreEolConfig::Lf,
        Some("crlf") => CoreEolConfig::Crlf,
        Some(other) => CoreEolConfig::Other(other.to_string()),
    };
    if let CoreEolConfig::Other(ref unknown_ce) = core_eol {
        return Err(AppError::invalid_input(format!(
            "仓库 core.eol 配置（{unknown_ce}）无法识别，无法证明单块 Discard 转换往返保真，已拒绝局部撤销"
        )));
    }

    // 5. 确认完全无任何转换属性/配置生效且不存在歧义过滤驱动时快速直通（零额外文件 I/O，不误拒普通无转换文件）；
    //    注意：当 autocrlf 非 false 时，即使 `text` 或 `crlf` 输出 `unset` 也不能短路，因为可能是字面 `text=unset`，须走真实往返校验。
    let definitely_no_conversion = !force_roundtrip_check
        && autocrlf == AutoCrlfConfig::FalseOrUnset
        && parsed.eol == EolAttrValue::Unspecified
        && matches!(parsed.text, TextAttrValue::Unspecified | TextAttrValue::Unset)
        && matches!(parsed.crlf, CrlfAttrValue::Unspecified | CrlfAttrValue::Unset);
    if definitely_no_conversion {
        return Ok(check_attr_raw);
    }

    // 6. 其余一切可能触发过滤器或行尾/文本转换的场景，
    //    一律以真实 Git clean + smudge 往返流式字节一致性作为放行前置条件（配合发布前未选字节逐字节校验，无 16 MiB 上限）。
    verify_real_git_clean_smudge_roundtrip_streaming(runner, env_state, binding, validated, cancel)
        .await?;

    Ok(check_attr_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_conversion_attrs_detects_empty_explicit_and_ambiguous_filters() {
        let raw_unset = b"a.txt\0filter\0unset\0a.txt\0crlf\0input\0";
        let parsed = parse_conversion_attrs(raw_unset);
        assert_eq!(parsed.unsupported_custom, None);
        assert!(!parsed.explicit_empty_filter);
        assert!(!parsed.explicit_unspecified_filter);
        assert!(parsed.ambiguous_unset_filter);
        assert_eq!(parsed.crlf, CrlfAttrValue::Input);

        let raw_empty = b"a.txt\0filter\0\0";
        let parsed_empty = parse_conversion_attrs(raw_empty);
        assert!(parsed_empty.explicit_empty_filter);
        assert!(!parsed_empty.explicit_unspecified_filter);
        assert!(!parsed_empty.ambiguous_unset_filter);

        let raw_unspec = b"a.txt\0filter\0unspecified\0";
        let parsed_unspec = parse_conversion_attrs(raw_unspec);
        assert!(parsed_unspec.explicit_unspecified_filter);

        let raw_plain = b"";
        let parsed_plain = parse_conversion_attrs(raw_plain);
        assert!(!parsed_plain.explicit_empty_filter);
        assert!(!parsed_plain.explicit_unspecified_filter);
        assert!(!parsed_plain.ambiguous_unset_filter);
    }

    #[test]
    fn config_defines_filter_driver_matches_exact_subsection_including_empty_name() {
        let cfg = b"filter.unset.clean\nsed '/^LOCAL:/d'\0filter.unset.smudge\ncat\0";
        assert!(config_defines_filter_driver(cfg, "unset"));
        assert!(!config_defines_filter_driver(cfg, "UNSET"));
        assert!(!config_defines_filter_driver(cfg, "unspecified"));
        assert!(!config_defines_filter_driver(cfg, ""));

        let cfg_unspec = b"filter.unspecified.process\nmy-proc\0";
        assert!(config_defines_filter_driver(cfg_unspec, "unspecified"));
        assert!(!config_defines_filter_driver(cfg_unspec, "unset"));

        let cfg_empty = b"filter..clean\nsed '/^LOCAL:/d'\0filter..smudge\ncat\0";
        assert!(config_defines_filter_driver(cfg_empty, ""));
        assert!(!config_defines_filter_driver(cfg_empty, "unset"));
    }
}
