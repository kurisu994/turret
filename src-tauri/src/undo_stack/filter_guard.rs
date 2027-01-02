//! 本地撤销外部内容过滤器（`smudge` / `filter.process` / Git LFS 等）探测、禁用与离线保护（R2-15）
//!
//! 关键安全保证：
//! - Git 配置不支持 `-c filter.*.smudge=` 通配符，因此先只读枚举当前仓库生效配置中的全部过滤器名称，
//!   为每个 `<name>` 精确注入 `-c filter.<name>.smudge= -c filter.<name>.process= -c filter.<name>.clean= -c filter.<name>.required=false`，
//!   彻底杜绝任何本地撤销 Git 命令拉起外部过滤器进程或触发隐式远端网络访问；
//! - 预览与执行前，通过只读 `git check-attr filter -z --stdin` 检查即将被 Git 检出或恢复的工作区路径，
//!   若存在路径命中了启用 `smudge` / `filter.process` 的外部过滤器，立即在任何写入前硬阻断（避免既不能联网又把裸指针误写进工作区）。

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::cli_writer::{
    build_readonly_aux_git_command_for_paths, path_for_git_env, run_command_with_stdin_file,
};
use crate::ipc::AppError;
use crate::platform::{self, ExclusiveTempDir};

use super::fs_safe::parse_safe_worktree_components;
use super::git_exec::{
    read_commit_tree_entries_readonly, run_readonly_git_bounded, UndoProbeContext,
    UNDO_PROBE_TIMEOUT,
};
use super::types::CapturedIndexSnapshot;

/// 读取仓库生效的外部过滤器配置或目标树 `.gitattributes` 时的有界 stdout 上限（4 MiB）
const FILTER_CONFIG_STDOUT_LIMIT_BYTES: usize = 4 * 1024 * 1024;

/// 单个 `.gitattributes` 文件允许离线还原用于 `check-attr` 核验的字节上限（1 MiB）
const MAX_TARGET_GITATTRIBUTES_BYTES: usize = 1024 * 1024;

/// 目标状态 `.gitattributes` 来源（用于核验目标提交树或目标暂存区是否对受影响路径启用了不同的外部过滤器，R3-11）
pub(crate) enum TargetAttributesSource<'a> {
    /// 目标提交树 OID（用于 Merge / CheckoutBranch 切回 `pre_head`）
    CommitTree(&'a str),
    /// 目标暂存区快照（用于 Hard Reset 恢复 `pre_index`）
    IndexSnapshot(&'a CapturedIndexSnapshot),
}

/// 仓库配置中探测到的单个外部过滤器摘要
#[derive(Debug, Clone, Default)]
pub(crate) struct ActiveExternalFilterConfig {
    pub(crate) has_smudge: bool,
    pub(crate) has_process: bool,
    pub(crate) has_clean: bool,
    pub(crate) required: bool,
}

impl ActiveExternalFilterConfig {
    /// 是否会在检出/恢复工作区时触发外部进程（`smudge` 或 `filter.process`）
    pub(crate) fn affects_checkout(&self) -> bool {
        self.has_smudge || self.has_process
    }
}

/// 纯只读探测仓库全部生效配置（含 local/global/system/include）中的 `filter.<name>.*` 定义
pub(crate) async fn detect_configured_filters_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<BTreeMap<String, ActiveExternalFilterConfig>, AppError> {
    let args = [
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--list"),
        OsString::from("--null"),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &args, &[], FILTER_CONFIG_STDOUT_LIMIT_BYTES, cancel)
            .await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "读取仓库过滤器配置输出超过预算上限，已拒绝本地撤销以确保离线安全",
        ));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "只读探测仓库外部过滤器配置失败，已按安全策略拒绝继续",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let mut filters: BTreeMap<String, ActiveExternalFilterConfig> = BTreeMap::new();
    for entry in bounded.output.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let (key_bytes, val_bytes) = match entry.iter().position(|&b| b == b'\n') {
            Some(pos) => (&entry[..pos], &entry[pos + 1..]),
            None => (entry, &b""[..]),
        };
        let key = String::from_utf8_lossy(key_bytes);
        let Some(rest) = key.strip_prefix("filter.") else {
            continue;
        };
        let Some((filter_name, var)) = rest.rsplit_once('.') else {
            continue;
        };
        if filter_name.is_empty() {
            continue;
        }
        let val = String::from_utf8_lossy(val_bytes).trim().to_string();
        let cfg = filters.entry(filter_name.to_string()).or_default();
        match var.to_ascii_lowercase().as_str() {
            "smudge" => cfg.has_smudge = !val.is_empty(),
            "process" => cfg.has_process = !val.is_empty(),
            "clean" => cfg.has_clean = !val.is_empty(),
            "required" => {
                cfg.required = !matches!(
                    val.to_ascii_lowercase().as_str(),
                    "" | "false" | "no" | "off" | "0"
                );
            }
            _ => {}
        }
    }
    Ok(filters)
}

/// 为所有已探测到的外部过滤器生成精确的 Git `-c` 禁用参数（绝不触发外部进程或远端访问，R2-15 / R3-11）
pub(crate) fn build_filter_disable_config_args(
    filters: &BTreeMap<String, ActiveExternalFilterConfig>,
) -> Vec<OsString> {
    let mut out = Vec::with_capacity(filters.len() * 8);
    for (name, cfg) in filters {
        if !cfg.has_smudge && !cfg.has_process && !cfg.has_clean && !cfg.required {
            continue;
        }
        out.push(OsString::from("-c"));
        out.push(OsString::from(format!("filter.{name}.smudge=")));
        out.push(OsString::from("-c"));
        out.push(OsString::from(format!("filter.{name}.process=")));
        out.push(OsString::from("-c"));
        out.push(OsString::from(format!("filter.{name}.clean=")));
        out.push(OsString::from("-c"));
        out.push(OsString::from(format!("filter.{name}.required=false")));
    }
    out
}

/// 为公共重扫（`git status` 等）构造禁用所有已配置外部过滤器（含 `clean`/`smudge`/`process`）的 `GIT_CONFIG_COUNT` 环境变量覆盖（兼容 Git 2.40+，R3-11）
pub(crate) fn build_filter_disable_git_config_envs(
    filters: &BTreeMap<String, ActiveExternalFilterConfig>,
    existing_extra_envs: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let mut kv_pairs: Vec<(String, String)> = Vec::new();
    // 保留现有 extra_envs 中可能已经存在的 GIT_CONFIG_* 条目，避免覆盖调用方原有隔离配置
    let existing_count: usize = existing_extra_envs
        .iter()
        .rev()
        .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
        .and_then(|(_, v)| v.to_str())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    for i in 0..existing_count {
        let key_name = format!("GIT_CONFIG_KEY_{i}");
        let val_name = format!("GIT_CONFIG_VALUE_{i}");
        let k_opt = existing_extra_envs
            .iter()
            .rev()
            .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(&key_name))
            .map(|(_, v)| v.to_string_lossy().into_owned());
        let v_opt = existing_extra_envs
            .iter()
            .rev()
            .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(&val_name))
            .map(|(_, v)| v.to_string_lossy().into_owned());
        if let (Some(k), Some(v)) = (k_opt, v_opt) {
            kv_pairs.push((k, v));
        }
    }

    let before_len = kv_pairs.len();
    for (name, cfg) in filters {
        if !cfg.has_smudge && !cfg.has_process && !cfg.has_clean && !cfg.required {
            continue;
        }
        kv_pairs.push((format!("filter.{name}.smudge"), String::new()));
        kv_pairs.push((format!("filter.{name}.process"), String::new()));
        kv_pairs.push((format!("filter.{name}.clean"), String::new()));
        kv_pairs.push((format!("filter.{name}.required"), "false".to_string()));
    }
    if kv_pairs.len() == before_len {
        return Vec::new();
    }

    let mut envs = Vec::with_capacity(1 + kv_pairs.len() * 2);
    envs.push((
        OsString::from("GIT_CONFIG_COUNT"),
        OsString::from(kv_pairs.len().to_string()),
    ));
    for (idx, (k, v)) in kv_pairs.into_iter().enumerate() {
        envs.push((OsString::from(format!("GIT_CONFIG_KEY_{idx}")), OsString::from(k)));
        envs.push((
            OsString::from(format!("GIT_CONFIG_VALUE_{idx}")),
            OsString::from(v),
        ));
    }
    envs
}

fn is_gitattributes_repo_path(raw: &[u8]) -> bool {
    raw == b".gitattributes" || raw.ends_with(b"/.gitattributes")
}

/// 在真实工作区上下文中纯只读解析仓库当前生效的 `core.attributesFile`（含 local/global/system/include 与 `~/` 展开），
/// 并将相对路径按真实工作区根目录解析为绝对路径，避免隔离目标工作区切换 `GIT_WORK_TREE` 与进程目录后失效（R3-11）。
///
/// - 未配置或配置值为空字符串时返回 `Ok(None)`，沿用 Git 原生默认属性文件/空值策略；
/// - 无法解析或配置读取超限/失败时 fail-closed 返回错误，遵循原安全降级策略；
/// - 指向不存在路径时仍返回按真实工作区解析后的绝对路径，既遵循 Git 原生静默忽略语义，又避免命中隔离临时目录旁的同名文件。
async fn resolve_effective_attributes_file_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<Option<PathBuf>, AppError> {
    let args = [
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--path"),
        OsString::from("--null"),
        OsString::from("--get"),
        OsString::from("core.attributesFile"),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &args, &[], FILTER_CONFIG_STDOUT_LIMIT_BYTES, cancel)
            .await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "读取仓库 core.attributesFile 配置输出超过预算上限，已拒绝本地撤销以确保离线安全",
        ));
    }
    if !bounded.output.success {
        // `git config --get` 退出码 1 且无输出表示该键未配置（unset），沿用 Git 默认属性文件策略
        if !bounded.output.timed_out
            && !bounded.output.stream_drain_timed_out
            && bounded.output.status_code == Some(1)
            && bounded.output.stdout.is_empty()
        {
            return Ok(None);
        }
        return Err(AppError::git_error(
            "只读解析仓库 core.attributesFile 配置失败，已按安全策略拒绝继续",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    // `--null` 输出仅剥离末尾单个 NUL 协议终止符，绝不裁剪路径字节中合法的前导/尾随空格
    let raw_path = bounded.output.stdout.strip_suffix(b"\0").ok_or_else(|| {
        AppError::git_error(
            "git config --path --null 输出缺少 NUL 终止符，无法可靠解析 core.attributesFile",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        )
    })?;
    if raw_path.contains(&0) {
        return Err(AppError::git_error(
            "git config --path --null 输出包含多余 NUL 字节，无法可靠解析 core.attributesFile",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    if raw_path.is_empty() {
        return Ok(None);
    }

    let parsed = platform::path_buf_from_raw_bytes(raw_path).map_err(|detail| {
        AppError::git_error(
            format!("解析 core.attributesFile 原始路径字节失败，已按安全策略拒绝继续: {detail}"),
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        )
    })?;

    // 与 `history_revert_continue_guard.rs` 保持一致：相对路径按真实工作区根目录解析为绝对路径
    let abs_path = if parsed.is_absolute() {
        parsed
    } else {
        pctx.worktree_root.join(parsed)
    };
    Ok(Some(abs_path))
}

/// 运行单次 `git check-attr --stdin -z filter --`（支持可选的隔离工作区与显式绝对 `core.attributesFile` 覆盖，用于核对目标提交树/目标索引中的 `.gitattributes`，R3-11）
async fn run_check_attr_filter_readonly(
    pctx: &UndoProbeContext,
    nul_paths_buf: Vec<u8>,
    disable_args: &[OsString],
    checkout_active_names: &BTreeSet<&str>,
    override_worktree: Option<&Path>,
    override_attributes_file: Option<&Path>,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<(String, String)>, AppError> {
    let (_tmp_dir, stdin_file) = tokio::task::spawn_blocking(move || {
        let dir = ExclusiveTempDir::new("turret-undo-check-attr")
            .map_err(|err| AppError::io_error(format!("创建过滤器属性探测临时目录失败: {err}")))?;
        let path = dir.path().join("paths.nul");
        let mut f = platform::create_private_file_new(&path)
            .map_err(|err| AppError::io_error(format!("创建过滤器属性探测文件失败: {err}")))?;
        f.write_all(&nul_paths_buf)
            .map_err(|err| AppError::io_error(format!("写入过滤器属性探测路径失败: {err}")))?;
        drop(f);
        let read_file = fs::File::open(&path)
            .map_err(|err| AppError::io_error(format!("打开过滤器属性探测文件失败: {err}")))?;
        Ok::<_, AppError>((dir, read_file))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备过滤器属性探测任务失败: {err}")))??;

    let runner =
        ProcessRunner::new(pctx.env_state.clone()).with_extra_envs(pctx.extra_envs.clone());
    let mut check_args = vec![
        OsString::from("-c"),
        OsString::from("protocol.allow=never"),
    ];
    check_args.extend(disable_args.iter().cloned());
    if let Some(attr_file) = override_attributes_file {
        let mut attr_kv = OsString::from("core.attributesFile=");
        attr_kv.push(path_for_git_env(attr_file));
        check_args.push(OsString::from("-c"));
        check_args.push(attr_kv);
    }
    check_args.extend([
        OsString::from("check-attr"),
        OsString::from("--stdin"),
        OsString::from("-z"),
        OsString::from("filter"),
        OsString::from("--"),
    ]);
    let wt_for_cmd = override_worktree.unwrap_or(&pctx.worktree_root);
    let mut cmd = build_readonly_aux_git_command_for_paths(
        &runner,
        wt_for_cmd,
        &pctx.git_dir,
        &pctx.common_dir,
        &check_args,
        &pctx.extra_envs,
    )?;
    if let Some(iso_wt) = override_worktree {
        // 指向隔离工作区与空虚拟索引，确保 `check-attr` 仅依据目标树/目标索引的 `.gitattributes` 与仓库/全局属性文件评估，
        // 不会混用当前真实 `.git/index` 中已变更的 `.gitattributes`
        cmd.env("GIT_WORK_TREE", path_for_git_env(iso_wt));
        cmd.env("GIT_INDEX_FILE", path_for_git_env(&iso_wt.join(".empty-idx")));
        cmd.current_dir(iso_wt);
    }
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("LANGUAGE", "C");
    cmd.env("GIT_NO_LAZY_FETCH", "1");

    let out = run_command_with_stdin_file(
        &pctx.env_state,
        cmd,
        stdin_file,
        cancel,
        Some(UNDO_PROBE_TIMEOUT),
    )
    .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            pctx.operation_id.clone(),
            "检测外部过滤器属性已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::git_error(
            "只读探测受影响路径的外部过滤器属性失败，已按安全策略拒绝继续",
            out.status_code,
            Some(out.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let mut parts: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
    if parts.last().is_some_and(|tail| tail.is_empty()) {
        parts.pop();
    }
    let mut conflicts = Vec::new();
    let (triples, _) = parts.as_chunks::<3>();
    for chunk in triples {
        let path_disp = String::from_utf8_lossy(chunk[0]).into_owned();
        let attr_name = String::from_utf8_lossy(chunk[1]);
        let attr_val = String::from_utf8_lossy(chunk[2]).into_owned();
        if attr_name != "filter" {
            continue;
        }
        if matches!(attr_val.as_str(), "unspecified" | "unset" | "set" | "") {
            continue;
        }
        if checkout_active_names.contains(attr_val.as_str()) {
            conflicts.push((path_disp, attr_val));
        }
    }
    Ok(conflicts)
}

/// 离线还原目标提交树或目标暂存区中的全部 `.gitattributes` 到独占临时目录以核验目标树属性（零过滤器调用，R3-11）。
/// 即使目标树/目标暂存区不包含任何 `.gitattributes`，仍返回空隔离工作区目录，
/// 以便 `git check-attr` 继续完整解析 `core.attributesFile`、`info/attributes` 等外部过滤属性，
/// 防止当前分支的 `-filter` 属性掩盖目标树恢复后重新生效的外部过滤器。
async fn stage_target_gitattributes_readonly(
    pctx: &UndoProbeContext,
    source: TargetAttributesSource<'_>,
    cancel: Option<&CancellationToken>,
) -> Result<ExclusiveTempDir, AppError> {
    let attr_blobs: Vec<(Vec<u8>, String)> = match source {
        TargetAttributesSource::CommitTree(commit_oid) => {
            let tree_entries = read_commit_tree_entries_readonly(
                pctx,
                commit_oid,
                FILTER_CONFIG_STDOUT_LIMIT_BYTES,
                cancel,
            )
            .await?;
            tree_entries
                .into_iter()
                .filter(|(p, mode, _)| *mode != 0o160000 && *mode != 0o120000 && is_gitattributes_repo_path(p))
                .map(|(p, _, oid)| (p, oid))
                .collect()
        }
        TargetAttributesSource::IndexSnapshot(snapshot) => snapshot
            .entries
            .iter()
            .filter(|e| {
                e.stage == 0
                    && !e.is_intent_to_add()
                    && !e.is_gitlink()
                    && e.mode != 0o120000
                    && is_gitattributes_repo_path(&e.raw_path)
            })
            .map(|e| (e.raw_path.clone(), e.blob_oid.clone()))
            .collect(),
    };

    let mut staged_contents: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(attr_blobs.len());
    for (raw_path, blob_oid) in attr_blobs {
        let cat_args = [
            OsString::from("cat-file"),
            OsString::from("blob"),
            OsString::from(&blob_oid),
        ];
        let bounded =
            run_readonly_git_bounded(pctx, &cat_args, &[], MAX_TARGET_GITATTRIBUTES_BYTES, cancel)
                .await?;
        if bounded.stdout_limit_reached {
            return Err(AppError::invalid_input(format!(
                "目标树属性文件「{}」体积超过安全检测上限，已拒绝本地自动撤销以确保内容准确",
                String::from_utf8_lossy(&raw_path)
            )));
        }
        if !bounded.output.success {
            return Err(AppError::git_error(
                format!(
                    "离线读取目标树属性文件「{}」失败，已按安全策略拒绝继续",
                    String::from_utf8_lossy(&raw_path)
                ),
                bounded.output.status_code,
                Some(bounded.output.sanitized_stderr()),
                pctx.operation_id.clone(),
                None,
                None,
            ));
        }
        staged_contents.push((raw_path, bounded.output.stdout));
    }

    let dir = tokio::task::spawn_blocking(move || -> Result<ExclusiveTempDir, AppError> {
        let tmp = ExclusiveTempDir::new("turret-undo-target-attrs")
            .map_err(|err| AppError::io_error(format!("创建目标树属性探测目录失败: {err}")))?;
        for (raw_path, content) in staged_contents {
            let (_, segments) = parse_safe_worktree_components(&raw_path)?;
            let mut cur = tmp.path().to_path_buf();
            for seg in &segments[..segments.len() - 1] {
                cur.push(seg);
                fs::create_dir_all(&cur).map_err(|err| {
                    AppError::io_error(format!("创建目标树属性父目录失败: {err}"))
                })?;
            }
            cur.push(&segments[segments.len() - 1]);
            let mut f = platform::create_private_file_new(&cur).map_err(|err| {
                AppError::io_error(format!("写入目标树 .gitattributes 临时文件失败: {err}"))
            })?;
            f.write_all(&content).map_err(|err| {
                AppError::io_error(format!("写入目标树 .gitattributes 内容失败: {err}"))
            })?;
        }
        Ok(tmp)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备目标树属性探测目录任务失败: {err}")))??;

    Ok(dir)
}

/// 探测给定受影响工作区路径列表中是否存在命中了活动外部过滤器（`smudge` / `filter.process`）的路径，
/// 同时核对当前工作区/索引属性与目标提交树/目标索引中的 `.gitattributes`（R2-15 / R3-11）。
///
/// 返回 `(所有命中的 (展示路径, 过滤器名) 列表, 用于禁用所有已配置过滤器的 -c 参数列表)`。
pub(crate) async fn detect_checkout_filter_conflicts_readonly(
    pctx: &UndoProbeContext,
    paths: &[Vec<u8>],
    target_attr_source: Option<TargetAttributesSource<'_>>,
    cancel: Option<&CancellationToken>,
) -> Result<(Vec<(String, String)>, Vec<OsString>), AppError> {
    let filters = detect_configured_filters_readonly(pctx, cancel).await?;
    let disable_args = build_filter_disable_config_args(&filters);
    let checkout_active_names: BTreeSet<&str> = filters
        .iter()
        .filter(|(_, cfg)| cfg.affects_checkout())
        .map(|(name, _)| name.as_str())
        .collect();
    if checkout_active_names.is_empty() || paths.is_empty() {
        return Ok((Vec::new(), disable_args));
    }

    let mut nul_buf = Vec::new();
    for p in paths {
        if !p.is_empty() {
            nul_buf.extend_from_slice(p);
            nul_buf.push(0);
        }
    }
    if nul_buf.is_empty() {
        return Ok((Vec::new(), disable_args));
    }

    let mut merged: BTreeSet<(String, String)> = BTreeSet::new();
    // 1. 核对当前工作区/索引生效的 filter 属性
    for pair in run_check_attr_filter_readonly(
        pctx,
        nul_buf.clone(),
        &disable_args,
        &checkout_active_names,
        None,
        None,
        cancel,
    )
    .await?
    {
        merged.insert(pair);
    }

    // 2. R3-11：无论目标提交树/目标暂存区是否包含 `.gitattributes`，始终在隔离工作区与空虚拟索引中按目标属性再核对一遍：
    //    既防止目标树恢复了不同的 `.gitattributes`，也防止当前分支通过 `.gitattributes`（如 `-filter`）临时关闭了
    //    `core.attributesFile` / `info/attributes` 中的外部过滤器，而在目标无 `.gitattributes` 树中重新生效；
    //    同时在真实工作区上下文预先解析有效的 `core.attributesFile`（含 `~/` 与相对路径），通过 `-c` 传入绝对路径
    if let Some(source) = target_attr_source {
        let effective_attributes_file =
            resolve_effective_attributes_file_readonly(pctx, cancel).await?;
        let target_attr_dir = stage_target_gitattributes_readonly(pctx, source, cancel).await?;
        for pair in run_check_attr_filter_readonly(
            pctx,
            nul_buf,
            &disable_args,
            &checkout_active_names,
            Some(target_attr_dir.path()),
            effective_attributes_file.as_deref(),
            cancel,
        )
        .await?
        {
            merged.insert(pair);
        }
    }

    Ok((merged.into_iter().collect(), disable_args))
}
