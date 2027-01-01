//! Remotes 只读读取引擎（12D.2，对应 c08）：
//! - 读取当前仓库全部已配置远端名，通过 `--show-origin --show-scope --list --null` 保留来源、顺序与原始值对应关系；
//! - 无论 Push URL 是否继承，均经 `git remote get-url --all --push` 实测有效推送地址（完整兼容 `pushInsteadOf`，W4A-R1-P1-03）；
//! - 复用 `resolve_remote_tracking_metadata_for_ref` 按有效 fetch refspec 准确归属 tracking 分支（消除嵌套远端误归属，W4A-R1-P1-02）；
//! - 为每个远端生成覆盖 URL 顺序、继承状态、refspec、关联分支与 tracking 引用的不可逆 SHA-256 配置指纹（W4A-R1-P1-01）；
//! - 对包含内嵌明文凭据、HTTP(S) 用户信息或敏感查询参数的 URL 执行统一脱敏并生成稳定不可逆 `entryId`（W4A-R1-P1-04 / P1-05）。

use super::upstream::resolve_remote_tracking_metadata_for_ref;
use super::{
    make_stale_state_error, run_readonly_git_c_locale, validate_handle_repo_id,
    verify_active_repo_session, verify_live_handle_paths_and_binding, GitRepoBinding,
    MAX_SCAN_CONSISTENCY_RETRIES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::git::cli_writer::{
    parse_git_version_major_minor, parse_remote_fetch_refspecs_from_config_null,
};
use crate::ipc::{
    validate_remote_list_request, AppError, RemoteEntry, RemoteListRequest, RemoteListResponse,
    RemoteUrlEntry,
};
use crate::ipc_m12::{push_url_contains_embedded_credentials, redact_push_url_for_error};
use crate::repo_manager::{sha256_hex, RepoHandle, RepoSessionToken};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Git `url.<base>.insteadOf` / `url.<base>.pushInsteadOf` 原始字节重写规则（用于写后精确核算有效 Fetch/Push URL 序列，W4A-R1-P1-04 / P1-06）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawUrlRewriteRule {
    pub(crate) base_bytes: Vec<u8>,
    pub(crate) prefix_bytes: Vec<u8>,
    pub(crate) is_push_only: bool,
}

/// 在给定规则列表中按 Git `remote.c` 规则查找匹配 `raw_url` 的最长前缀规则（同长度先声明者胜出，支持空前缀）
fn find_longest_matching_url_rewrite_rule<'a>(
    raw_url: &[u8],
    rules: &'a [RawUrlRewriteRule],
    push_only: bool,
) -> Option<&'a RawUrlRewriteRule> {
    let mut best: Option<&RawUrlRewriteRule> = None;
    for rule in rules {
        if rule.is_push_only != push_only {
            continue;
        }
        if raw_url.starts_with(&rule.prefix_bytes) {
            let better = match best {
                None => true,
                Some(prev) => rule.prefix_bytes.len() > prev.prefix_bytes.len(),
            };
            if better {
                best = Some(rule);
            }
        }
    }
    best
}

/// 严格按 Git `remote.c` `alias_url()` 原始字节语义计算单条 URL 经过重写后的有效字节序列（W4A-R1-P1-04 / P1-06）：
/// - Fetch URL 与显式 `pushurl`：`allow_push_instead_of = false`，仅匹配最长 `insteadOf`；
/// - 单条 `pushInsteadOf` 探测：`allow_push_instead_of = true`，
///   优先匹配最长 `pushInsteadOf`，仅当无任何 `pushInsteadOf` 命中时回退匹配最长 `insteadOf`。
pub(crate) fn apply_git_url_rewrite_bytes(
    raw_url: &[u8],
    rules: &[RawUrlRewriteRule],
    allow_push_instead_of: bool,
) -> Vec<u8> {
    let matched = if allow_push_instead_of {
        find_longest_matching_url_rewrite_rule(raw_url, rules, true)
            .or_else(|| find_longest_matching_url_rewrite_rule(raw_url, rules, false))
    } else {
        find_longest_matching_url_rewrite_rule(raw_url, rules, false)
    };
    match matched {
        Some(rule) => {
            let suffix = &raw_url[rule.prefix_bytes.len()..];
            let mut out = Vec::with_capacity(rule.base_bytes.len() + suffix.len());
            out.extend_from_slice(&rule.base_bytes);
            out.extend_from_slice(suffix);
            out
        }
        None => raw_url.to_vec(),
    }
}

/// 严格按 Git `remote.c`（`add_pushurl_alias` + `pushurl_for_remote`）的**集合级**语义计算继承态有效 Push URL 原始字节序列（W4A-R1-P1-04）：
/// - 先对全部原始 Fetch URL 逐条匹配最长 `pushInsteadOf` 规则，构造仅包含命中项的重写地址集合；
/// - 若存在至少一条命中 `pushInsteadOf`，直接采用该集合（绝不将未命中的 Fetch URL 拼接回来）；
/// - 仅当全部 Fetch URL 均未命中任何 `pushInsteadOf` 时，回退继承全部 Fetch URL（逐条应用最长 `insteadOf`）。
pub(crate) fn compute_expected_inherited_push_url_bytes(
    raw_fetch_urls: &[Vec<u8>],
    rules: &[RawUrlRewriteRule],
) -> Vec<Vec<u8>> {
    let mut push_rewritten: Vec<Vec<u8>> = Vec::new();
    for raw in raw_fetch_urls {
        if let Some(rule) = find_longest_matching_url_rewrite_rule(raw, rules, true) {
            let suffix = &raw[rule.prefix_bytes.len()..];
            let mut out = Vec::with_capacity(rule.base_bytes.len() + suffix.len());
            out.extend_from_slice(&rule.base_bytes);
            out.extend_from_slice(suffix);
            push_rewritten.push(out);
        }
    }
    if !push_rewritten.is_empty() {
        return push_rewritten;
    }
    raw_fetch_urls
        .iter()
        .map(|raw| apply_git_url_rewrite_bytes(raw, rules, false))
        .collect()
}

/// 写端与读端共享的单条原始远端 URL 配置记录（含无损原始字节、展示值、来源、物理槽位序号、可编辑性与稳定条目标识）
#[derive(Debug, Clone)]
pub(crate) struct DetailedRemoteUrlEntry {
    pub(crate) entry_id: String,
    pub(crate) raw_value: String,
    /// 未经 `from_utf8_lossy` 转换的配置原始字节（供无损定位、写后核对与回滚校验，W4A-R1-P1-06）
    pub(crate) raw_bytes: Vec<u8>,
    pub(crate) display_url: String,
    pub(crate) has_redacted_credentials: bool,
    pub(crate) source_scope: String,
    #[allow(dead_code)]
    pub(crate) canonical_origin: String,
    pub(crate) editable: bool,
    /// 直接位于当前仓库主 `.git/config` 内的精确物理出现序号（包含空值重置条目所占槽位，W4A-R1-P1-04）
    pub(crate) local_physical_index: Option<usize>,
}

impl DetailedRemoteUrlEntry {
    pub(crate) fn to_public(&self) -> RemoteUrlEntry {
        RemoteUrlEntry {
            entry_id: self.entry_id.clone(),
            display_url: self.display_url.clone(),
            has_redacted_credentials: self.has_redacted_credentials,
            source_scope: self.source_scope.clone(),
            editable: self.editable,
        }
    }
}

/// 写端用于检测跨配置来源交错与写后/回滚全序列无损核验的单条原始 URL 配置槽位（纯内部结构，不改变外部 DTO，W4A-R1-P1-04 / P1-06）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawRemoteUrlConfigSlot {
    pub(crate) scope: String,
    pub(crate) canonical_origin: String,
    pub(crate) raw_value: String,
    /// 未经 UTF-8 替换的原始字节（纳入 `PartialEq`/`Eq` 以防止非 UTF-8 字节改写被有损比对放过，W4A-R1-P1-06）
    pub(crate) raw_bytes: Vec<u8>,
    pub(crate) is_empty_reset: bool,
    pub(crate) editable: bool,
    pub(crate) local_physical_index: Option<usize>,
}

/// 单个远端的完整内部快照（供只读查询转换为 `RemoteEntry`，并供写端核验配置指纹、来源隔离与精确编辑）
#[derive(Debug, Clone)]
pub(crate) struct DetailedRemoteSnapshot {
    pub(crate) entry: RemoteEntry,
    /// Git 展开后的原始有效 Fetch URL 列表（lossy 展示辅助）
    pub(crate) raw_effective_fetch_urls: Vec<String>,
    /// Git 展开后的原始有效 Push URL 列表（lossy 展示辅助）
    pub(crate) raw_effective_push_urls: Vec<String>,
    /// Git 展开后的无损原始字节有效 Fetch URL 列表（供写后与回滚逐字节核验，W4A-R1-P1-06）
    pub(crate) raw_effective_fetch_url_bytes: Vec<Vec<u8>>,
    /// Git 展开后的无损原始字节有效 Push URL 列表（供写后与回滚逐字节核验，W4A-R1-P1-06）
    pub(crate) raw_effective_push_url_bytes: Vec<Vec<u8>>,
    /// 生效的 `remote.<name>.url` 配置条目详情（携带主配置精确物理槽位）
    pub(crate) fetch_url_entries: Vec<DetailedRemoteUrlEntry>,
    /// 生效的显式 `remote.<name>.pushurl` 配置条目详情（携带主配置精确物理槽位）
    pub(crate) push_url_entries: Vec<DetailedRemoteUrlEntry>,
    /// 全源按 Git 展开顺序保留的 `remote.<name>.url` 原始槽位（含外部 include 与空值重置项，W4A-R1-P1-04 / P1-06）
    pub(crate) all_fetch_url_slots: Vec<RawRemoteUrlConfigSlot>,
    /// 全源按 Git 展开顺序保留的 `remote.<name>.pushurl` 原始槽位（含外部 include 与空值重置项，W4A-R1-P1-04 / P1-06）
    pub(crate) all_push_url_slots: Vec<RawRemoteUrlConfigSlot>,
    /// 全源原始 `remote.<name>.pushurl` 中是否存在任意非主 `.git/config` 条目（即使被本地空值重置，防恢复继承后复活，W4A-R1-P1-04）
    pub(crate) has_non_local_pushurl: bool,
    /// 该远端全部 `remote.<name>.*` 配置键中来自非仓库主 `.git/config` 的来源集合（W4A-R2-P1-01）
    pub(crate) non_local_config_sources: Vec<String>,
    /// 指向该远端的 `branch.*.remote` / `branch.*.pushRemote` 若来自非仓库主 `.git/config` 的来源集合（W4A-R2-P1-01）
    pub(crate) non_local_branch_association_sources: Vec<String>,
}

/// 整个仓库的完整远端只读快照（包含所有远端详情、全部 fetch refspec、URL 重写规则、来源审计及非 UTF-8 标记）
#[derive(Debug, Clone)]
pub(crate) struct DetailedRemotesSnapshot {
    pub(crate) remotes: Vec<DetailedRemoteSnapshot>,
    pub(crate) fetch_refspecs_by_remote: HashMap<String, Vec<String>>,
    pub(crate) has_non_utf8_fetch_refspec_by_remote: HashMap<String, bool>,
    /// 按远端名记录任意非仓库主 `.git/config` 来源的 `remote.<name>.*` 配置层（含未出现在 `git remote` 的孤立外部节，W4A-R2-P1-01）
    pub(crate) non_local_remote_config_sources_by_remote: HashMap<String, Vec<String>>,
    /// 全源按 Git 展开声明顺序收集的 `url.<base>.(push)insteadOf` 原始字节规则（W4A-R1-P1-04 / P1-06）
    pub(crate) url_rewrite_rules: Vec<RawUrlRewriteRule>,
    /// 当前 Git 版本是否启用 Git 2.46+ 空 `url=` / `pushurl=` 重置前序语义（供写前预检外部重置槽位，W4A-R5-P1-01）
    pub(crate) empty_url_resets_previous: bool,
}

/// 纳入配置指纹的单条分支关联明细（精确区分上游关联、仅推送关联与双向关联，并保留完整有序 merge 列表，W4A-R1-P1-01）
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct BranchRemoteFingerprintRecord {
    branch_name: String,
    branch_exists: bool,
    association_kind: &'static str,
    configured_remote: Option<String>,
    configured_push_remote: Option<String>,
    merge_refs: Vec<String>,
}

/// 从 `git config --includes --show-origin --show-scope --list --null` 解析出的原始远端配置数据
#[derive(Debug, Default)]
struct ParsedScopedRemotesConfig {
    url_entries: HashMap<String, Vec<RawScopedConfigItem>>,
    all_url_items_raw: HashMap<String, Vec<RawScopedConfigItem>>,
    push_url_entries: HashMap<String, Vec<RawScopedConfigItem>>,
    all_push_url_items_raw: HashMap<String, Vec<RawScopedConfigItem>>,
    has_non_local_pushurl: HashMap<String, bool>,
    non_local_remote_sources: HashMap<String, BTreeSet<String>>,
    fetch_refspecs: HashMap<String, Vec<String>>,
    push_refspecs: HashMap<String, Vec<String>>,
    mirror_values: HashMap<String, String>,
    tag_opt_values: HashMap<String, String>,
    remote_push_default: Option<String>,
    has_non_utf8_fetch: HashMap<String, bool>,
    branch_remotes: HashMap<String, (String, String, bool)>,
    branch_merges: HashMap<String, Vec<String>>,
    branch_push_remotes: HashMap<String, (String, String, bool)>,
    url_rewrite_rules: Vec<RawUrlRewriteRule>,
    /// 供复用 `parse_remote_fetch_refspecs_from_config_null` 的纯 `key\nvalue\0` 字节流
    plain_kv_null_bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct RawScopedConfigItem {
    scope: String,
    canonical_origin: String,
    raw_value: String,
    raw_bytes: Vec<u8>,
    is_empty_reset: bool,
    editable: bool,
    local_physical_index: Option<usize>,
    global_occurrence_index: usize,
}

/// 长度前缀编码原始字节到指纹缓冲区，防止字段拼接产生哈希碰撞歧义并无损保留非 UTF-8 字节
fn push_len_prefixed_bytes(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    buf.extend_from_slice(bytes);
}

/// 长度前缀编码字符串到指纹缓冲区，防止字段拼接产生哈希碰撞歧义
fn push_len_prefixed(buf: &mut Vec<u8>, s: &str) {
    push_len_prefixed_bytes(buf, s.as_bytes());
}

/// 规范化 `--show-origin` 的 `file:<path>` 路径并判定其是否直接指向当前仓库主 `.git/config`
fn classify_config_source(
    scope: &str,
    origin_raw: &str,
    worktree_root: &Path,
    canonical_local_config: Option<&Path>,
) -> (String, String, bool) {
    if let Some(raw_path) = origin_raw.strip_prefix("file:") {
        let p = PathBuf::from(raw_path);
        let resolved = if p.is_absolute() {
            p
        } else {
            worktree_root.join(p)
        };
        let canonical = fs::canonicalize(&resolved).unwrap_or(resolved);
        let canonical_str = canonical.to_string_lossy().into_owned();
        if scope.eq_ignore_ascii_case("local") {
            let is_direct_local_config = canonical_local_config
                .is_some_and(|expected| expected == canonical.as_path());
            if is_direct_local_config {
                return ("local".to_string(), canonical_str, true);
            }
            // 通过 `.git/config` 内 `include.path` / `includeIf` 引入的外部文件：scope 为 local，但不可由本地编辑误改
            return ("included".to_string(), canonical_str, false);
        }
        return (scope.to_ascii_lowercase(), canonical_str, false);
    }
    (
        scope.to_ascii_lowercase(),
        origin_raw.to_string(),
        false,
    )
}

/// 计算单条 URL 配置项的稳定不可逆条目标识（64 位小写 SHA-256，覆盖远端名、类型、来源、物理槽位与原始值）
fn compute_url_entry_id(
    remote_name: &str,
    kind: &str,
    item: &RawScopedConfigItem,
    effective_index: usize,
) -> String {
    let mut buf = Vec::with_capacity(256);
    push_len_prefixed(&mut buf, "turret-remote-url-entry-v2");
    push_len_prefixed(&mut buf, remote_name);
    push_len_prefixed(&mut buf, kind);
    push_len_prefixed(&mut buf, &item.scope);
    push_len_prefixed(&mut buf, &item.canonical_origin);
    push_len_prefixed(&mut buf, &effective_index.to_string());
    push_len_prefixed(&mut buf, &item.global_occurrence_index.to_string());
    push_len_prefixed(
        &mut buf,
        &item
            .local_physical_index
            .map(|i| i.to_string())
            .unwrap_or_else(|| "none".to_string()),
    );
    push_len_prefixed_bytes(&mut buf, &item.raw_bytes);
    sha256_hex(&buf)
}

/// 探测当前 Git 版本是否支持 Git 2.46+ 的空 `url`/`pushurl` 重置前序语义（只读，失败时保守视为支持 2.46+ 并配合实测）
async fn probe_git_empty_url_resets_previous(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<bool, AppError> {
    let args = [OsString::from("--version")];
    let out =
        run_readonly_git_c_locale(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if out.cancelled {
        return Err(AppError::cancelled(None, "探测 Git 版本已取消", None, None));
    }
    if out.success {
        if let Some(ver) = parse_git_version_major_minor(&out.stdout_lossy()) {
            return Ok(ver >= (2, 46));
        }
    }
    Ok(true)
}

/// 从 `git config --includes --show-origin --show-scope --list --null` 原始字节解析全源远端与分支配置
fn parse_scoped_remotes_config_null(
    raw: &[u8],
    binding: &GitRepoBinding,
    empty_url_resets_previous: bool,
) -> Result<ParsedScopedRemotesConfig, AppError> {
    let mut parsed = ParsedScopedRemotesConfig::default();
    let local_cfg_path = binding.common_dir.join("config");
    let canonical_local_config = fs::canonicalize(&local_cfg_path).ok().or(Some(local_cfg_path));
    let mut local_url_phys_counter: HashMap<String, usize> = HashMap::new();
    let mut local_pushurl_phys_counter: HashMap<String, usize> = HashMap::new();
    let mut global_url_occ_counter: HashMap<String, usize> = HashMap::new();
    let mut global_pushurl_occ_counter: HashMap<String, usize> = HashMap::new();

    let mut parts = raw.split(|&b| b == 0);
    while let Some(scope_bytes) = parts.next() {
        if scope_bytes.is_empty() {
            continue;
        }
        let Some(origin_bytes) = parts.next() else {
            return Err(AppError::git_error(
                "解析 git config --show-scope --show-origin 输出失败（缺少 origin 段）",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let Some(kv_bytes) = parts.next() else {
            return Err(AppError::git_error(
                "解析 git config --show-scope --show-origin 输出失败（缺少键值段）",
                None,
                None,
                None,
                None,
                None,
            ));
        };

        // 同步组装纯 `key\nvalue\0` 字节流以直接复用 `parse_remote_fetch_refspecs_from_config_null`
        parsed.plain_kv_null_bytes.extend_from_slice(kv_bytes);
        parsed.plain_kv_null_bytes.push(0);

        let scope_raw = String::from_utf8_lossy(scope_bytes);
        let origin_raw = String::from_utf8_lossy(origin_bytes);
        let (key_bytes, val_bytes) = match kv_bytes.iter().position(|&b| b == b'\n') {
            Some(pos) => (&kv_bytes[..pos], &kv_bytes[pos + 1..]),
            None => (kv_bytes, &b""[..]),
        };
        let key = String::from_utf8_lossy(key_bytes);

        if key.eq_ignore_ascii_case("remote.pushdefault") {
            let val_lossy = String::from_utf8_lossy(val_bytes).into_owned();
            if val_lossy.is_empty() {
                parsed.remote_push_default = None;
            } else {
                parsed.remote_push_default = Some(val_lossy);
            }
            continue;
        }

        // 无损采集全源 `url.<base>.insteadOf` 与 `url.<base>.pushInsteadOf` 重写规则（按声明顺序保留原始字节，W4A-R1-P1-04 / P1-06）
        if let Some(after_url) = key_bytes.strip_prefix(b"url.") {
            if let Some(last_dot) = after_url.iter().rposition(|&b| b == b'.') {
                let base_bytes = &after_url[..last_dot];
                let var_bytes = &after_url[last_dot + 1..];
                if !base_bytes.is_empty() {
                    if var_bytes.eq_ignore_ascii_case(b"insteadof") {
                        parsed.url_rewrite_rules.push(RawUrlRewriteRule {
                            base_bytes: base_bytes.to_vec(),
                            prefix_bytes: val_bytes.to_vec(),
                            is_push_only: false,
                        });
                    } else if var_bytes.eq_ignore_ascii_case(b"pushinsteadof") {
                        parsed.url_rewrite_rules.push(RawUrlRewriteRule {
                            base_bytes: base_bytes.to_vec(),
                            prefix_bytes: val_bytes.to_vec(),
                            is_push_only: true,
                        });
                    }
                }
            }
            continue;
        }

        if let Some(rest) = key.strip_prefix("remote.") {
            if let Some((remote_name, var_name)) = rest.rsplit_once('.') {
                if remote_name.is_empty() {
                    continue;
                }
                let (source_scope, canonical_origin, editable) = classify_config_source(
                    &scope_raw,
                    &origin_raw,
                    &binding.worktree_root,
                    canonical_local_config.as_deref(),
                );
                // W4A-R2-P1-01：记录任意非主 `.git/config` 来源的 `remote.<name>.*` 配置层，防止 Rename/Delete 遗留外部节
                if !editable {
                    parsed
                        .non_local_remote_sources
                        .entry(remote_name.to_string())
                        .or_default()
                        .insert(source_scope.clone());
                }

                let val_utf8 = std::str::from_utf8(val_bytes);
                let val_lossy = String::from_utf8_lossy(val_bytes).into_owned();
                if var_name.eq_ignore_ascii_case("url") {
                    let local_physical_index = if editable {
                        let c = local_url_phys_counter
                            .entry(remote_name.to_string())
                            .or_insert(0);
                        let idx = *c;
                        *c += 1;
                        Some(idx)
                    } else {
                        None
                    };
                    let occ_c = global_url_occ_counter
                        .entry(remote_name.to_string())
                        .or_insert(0);
                    let global_occurrence_index = *occ_c;
                    *occ_c += 1;
                    let is_empty_reset = val_bytes.is_empty();
                    let item = RawScopedConfigItem {
                        scope: source_scope,
                        canonical_origin,
                        raw_value: val_lossy,
                        raw_bytes: val_bytes.to_vec(),
                        is_empty_reset,
                        editable,
                        local_physical_index,
                        global_occurrence_index,
                    };
                    parsed
                        .all_url_items_raw
                        .entry(remote_name.to_string())
                        .or_default()
                        .push(item.clone());

                    let list = parsed
                        .url_entries
                        .entry(remote_name.to_string())
                        .or_default();
                    if is_empty_reset {
                        // Git 2.46+ 支持空 URL 重置前序；Git 2.40–2.45 不清空前序列表
                        if empty_url_resets_previous {
                            list.clear();
                        }
                    } else {
                        list.push(item);
                    }
                } else if var_name.eq_ignore_ascii_case("pushurl") {
                    if !editable {
                        parsed
                            .has_non_local_pushurl
                            .insert(remote_name.to_string(), true);
                    }
                    let local_physical_index = if editable {
                        let c = local_pushurl_phys_counter
                            .entry(remote_name.to_string())
                            .or_insert(0);
                        let idx = *c;
                        *c += 1;
                        Some(idx)
                    } else {
                        None
                    };
                    let occ_c = global_pushurl_occ_counter
                        .entry(remote_name.to_string())
                        .or_insert(0);
                    let global_occurrence_index = *occ_c;
                    *occ_c += 1;
                    let is_empty_reset = val_bytes.is_empty();
                    let item = RawScopedConfigItem {
                        scope: source_scope,
                        canonical_origin,
                        raw_value: val_lossy,
                        raw_bytes: val_bytes.to_vec(),
                        is_empty_reset,
                        editable,
                        local_physical_index,
                        global_occurrence_index,
                    };
                    parsed
                        .all_push_url_items_raw
                        .entry(remote_name.to_string())
                        .or_default()
                        .push(item.clone());

                    let list = parsed
                        .push_url_entries
                        .entry(remote_name.to_string())
                        .or_default();
                    if is_empty_reset {
                        // Git 2.46+ 空 pushurl 清空前序配置的多值列表；Git 2.40–2.45 不清空前序
                        if empty_url_resets_previous {
                            list.clear();
                        }
                    } else {
                        list.push(item);
                    }
                } else if var_name.eq_ignore_ascii_case("fetch") {
                    if val_utf8.is_err() {
                        parsed
                            .has_non_utf8_fetch
                            .insert(remote_name.to_string(), true);
                    }
                    // W4A-R1-P0-01 / W4A-R4-P0-01：Git 中空 `remote.<name>.fetch =` 绝不清空先前累积的 refspec，
                    // 且严禁对配置值做 Unicode `.trim()` 以保留尾部 `U+00A0` 等合法引用字符
                    parsed
                        .fetch_refspecs
                        .entry(remote_name.to_string())
                        .or_default()
                        .push(val_lossy);
                } else if var_name.eq_ignore_ascii_case("push") {
                    // 同样原样保留全部 push refspec 条目纳入指纹，禁止按 URL 清空或裁切合法引用字符
                    parsed
                        .push_refspecs
                        .entry(remote_name.to_string())
                        .or_default()
                        .push(val_lossy);
                } else if var_name.eq_ignore_ascii_case("mirror") {
                    parsed
                        .mirror_values
                        .insert(remote_name.to_string(), val_lossy);
                } else if var_name.eq_ignore_ascii_case("tagopt") {
                    parsed
                        .tag_opt_values
                        .insert(remote_name.to_string(), val_lossy);
                }
            }
        } else if let Some(rest) = key.strip_prefix("branch.") {
            if let Some((branch_name, var_name)) = rest.rsplit_once('.') {
                if branch_name.is_empty() {
                    continue;
                }
                let (source_scope, _canonical_origin, editable) = classify_config_source(
                    &scope_raw,
                    &origin_raw,
                    &binding.worktree_root,
                    canonical_local_config.as_deref(),
                );
                let value = String::from_utf8_lossy(val_bytes).into_owned();
                if var_name.eq_ignore_ascii_case("remote") {
                    if value.is_empty() {
                        parsed.branch_remotes.remove(branch_name);
                    } else {
                        parsed
                            .branch_remotes
                            .insert(branch_name.to_string(), (value, source_scope, editable));
                    }
                } else if var_name.eq_ignore_ascii_case("merge") {
                    // W4A-R1-P1-01：完整保留有序多值 `branch.<name>.merge` 列表（含空值）纳入配置指纹
                    parsed
                        .branch_merges
                        .entry(branch_name.to_string())
                        .or_default()
                        .push(value);
                } else if var_name.eq_ignore_ascii_case("pushremote") {
                    if value.is_empty() {
                        parsed.branch_push_remotes.remove(branch_name);
                    } else {
                        parsed
                            .branch_push_remotes
                            .insert(branch_name.to_string(), (value, source_scope, editable));
                    }
                }
            }
        }
    }

    Ok(parsed)
}

/// 纯只读查询指定远端的全部有效 Fetch URL 或 Push URL 原始字节序列（保留多值顺序、非 UTF-8 原始字节与 Git `insteadOf`/`pushInsteadOf` 语义，W4A-R1-P1-06）
async fn read_remote_url_bytes_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    remote_name: &str,
    push: bool,
) -> Result<Vec<Vec<u8>>, AppError> {
    let mut args = vec![
        OsString::from("remote"),
        OsString::from("get-url"),
        OsString::from("--all"),
    ];
    if push {
        args.push(OsString::from("--push"));
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(remote_name));

    let output =
        run_readonly_git_c_locale(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(None, "查询远端地址已取消", None, None));
    }
    if !output.success {
        let stderr_lower = output.stderr_lossy().to_ascii_lowercase();
        if stderr_lower.contains("no such remote") {
            return Ok(Vec::new());
        }
        return Err(output.to_git_error(
            &format!(
                "查询远端 '{remote_name}' {}地址失败",
                if push { "Push " } else { "Fetch " }
            ),
            None,
        ));
    }

    let urls = output
        .stdout
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(|line| line.to_vec())
        .collect();
    Ok(urls)
}

/// 纯只读经 `git symbolic-ref -q --no-recurse -- <ref_name>` 读取单跳符号引用目标（兼容 `files` 与 `reftable`，用于指纹捕捉中间跳变更，W4A-R4-P0-01）
async fn read_symref_direct_target_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    ref_name: &str,
) -> Result<Option<String>, AppError> {
    let args = [
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("--no-recurse"),
        OsString::from("--"),
        OsString::from(ref_name),
    ];
    let out =
        run_readonly_git_c_locale(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if out.cancelled {
        return Err(AppError::cancelled(None, "读取符号引用目标已取消", None, None));
    }
    if out.success {
        let target = String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(&['\r', '\n'][..])
            .to_string();
        return Ok((!target.is_empty()).then_some(target));
    }
    Ok(None)
}

/// 对单个 URL 做安全脱敏：含内嵌凭据/userinfo/敏感查询参数时遮蔽并返回 `(脱敏后URL, true)`；
/// 正常无密码 SSH/SCP 地址保持原样返回 `(raw, false)` 以继续允许正常编辑（W4A-R1-P1-05）
pub(crate) fn sanitize_remote_url_for_display(raw: &str) -> (String, bool) {
    if push_url_contains_embedded_credentials(raw) {
        (redact_push_url_for_error(raw), true)
    } else {
        (raw.to_string(), false)
    }
}

/// 计算单个远端的不可逆配置与影响范围指纹（64 位小写 SHA-256，保留 URL 原始字节，W4A-R1-P1-01 / P1-04 / P1-06 / R2-P1-01）
#[allow(clippy::too_many_arguments)]
fn compute_remote_config_fingerprint(
    remote_name: &str,
    raw_fetch_url_bytes: &[Vec<u8>],
    raw_push_url_bytes: &[Vec<u8>],
    push_url_inherited: bool,
    fetch_entries: &[DetailedRemoteUrlEntry],
    push_entries: &[DetailedRemoteUrlEntry],
    all_raw_url_items: &[RawScopedConfigItem],
    all_raw_push_items: &[RawScopedConfigItem],
    fetch_refspecs: &[String],
    push_refspecs: &[String],
    mirror_val: Option<&str>,
    tag_opt_val: Option<&str>,
    remote_push_default: Option<&str>,
    non_local_sources: &[String],
    branch_records: &[BranchRemoteFingerprintRecord],
    tracking_ref_records: &[(String, String, String)],
) -> String {
    let mut buf = Vec::with_capacity(768);
    push_len_prefixed(&mut buf, "turret-remote-config-fp-v2");
    push_len_prefixed(&mut buf, remote_name);
    push_len_prefixed(&mut buf, if push_url_inherited { "1" } else { "0" });

    push_len_prefixed(&mut buf, "eff-fetch");
    push_len_prefixed(&mut buf, &raw_fetch_url_bytes.len().to_string());
    for u in raw_fetch_url_bytes {
        push_len_prefixed_bytes(&mut buf, u);
    }

    push_len_prefixed(&mut buf, "eff-push");
    push_len_prefixed(&mut buf, &raw_push_url_bytes.len().to_string());
    for u in raw_push_url_bytes {
        push_len_prefixed_bytes(&mut buf, u);
    }

    push_len_prefixed(&mut buf, "cfg-fetch-entries");
    push_len_prefixed(&mut buf, &fetch_entries.len().to_string());
    for e in fetch_entries {
        push_len_prefixed(&mut buf, &e.entry_id);
    }

    push_len_prefixed(&mut buf, "cfg-push-entries");
    push_len_prefixed(&mut buf, &push_entries.len().to_string());
    for e in push_entries {
        push_len_prefixed(&mut buf, &e.entry_id);
    }

    // 纳入完整原始物理槽位与空值重置序列（保留无损原始字节，覆盖 Git 2.46+ 空 URL/pushurl 重置变更）
    push_len_prefixed(&mut buf, "raw-url-items");
    push_len_prefixed(&mut buf, &all_raw_url_items.len().to_string());
    for item in all_raw_url_items {
        push_len_prefixed(&mut buf, &item.scope);
        push_len_prefixed(&mut buf, &item.canonical_origin);
        push_len_prefixed(&mut buf, if item.is_empty_reset { "1" } else { "0" });
        push_len_prefixed_bytes(&mut buf, &item.raw_bytes);
    }

    push_len_prefixed(&mut buf, "raw-pushurl-items");
    push_len_prefixed(&mut buf, &all_raw_push_items.len().to_string());
    for item in all_raw_push_items {
        push_len_prefixed(&mut buf, &item.scope);
        push_len_prefixed(&mut buf, &item.canonical_origin);
        push_len_prefixed(&mut buf, if item.is_empty_reset { "1" } else { "0" });
        push_len_prefixed_bytes(&mut buf, &item.raw_bytes);
    }

    push_len_prefixed(&mut buf, "fetch-refspecs");
    push_len_prefixed(&mut buf, &fetch_refspecs.len().to_string());
    for s in fetch_refspecs {
        push_len_prefixed(&mut buf, s);
    }

    push_len_prefixed(&mut buf, "push-refspecs");
    push_len_prefixed(&mut buf, &push_refspecs.len().to_string());
    for s in push_refspecs {
        push_len_prefixed(&mut buf, s);
    }

    push_len_prefixed(&mut buf, "mirror");
    push_len_prefixed(&mut buf, mirror_val.unwrap_or(""));
    push_len_prefixed(&mut buf, "tagopt");
    push_len_prefixed(&mut buf, tag_opt_val.unwrap_or(""));
    push_len_prefixed(&mut buf, "pushdefault");
    push_len_prefixed(
        &mut buf,
        remote_push_default
            .filter(|v| *v == remote_name)
            .unwrap_or(""),
    );

    push_len_prefixed(&mut buf, "non-local-sources");
    push_len_prefixed(&mut buf, &non_local_sources.len().to_string());
    for s in non_local_sources {
        push_len_prefixed(&mut buf, s);
    }

    // W4A-R1-P1-01：完整编码分支真实 remote、pushRemote、关联类型（upstream_only / push_only / upstream_and_push）与完整有序 merge 列表
    push_len_prefixed(&mut buf, "branch-associations");
    push_len_prefixed(&mut buf, &branch_records.len().to_string());
    for rec in branch_records {
        push_len_prefixed(&mut buf, &rec.branch_name);
        push_len_prefixed(&mut buf, if rec.branch_exists { "1" } else { "0" });
        push_len_prefixed(&mut buf, rec.association_kind);
        push_len_prefixed(&mut buf, rec.configured_remote.as_deref().unwrap_or(""));
        push_len_prefixed(
            &mut buf,
            rec.configured_push_remote.as_deref().unwrap_or(""),
        );
        push_len_prefixed(&mut buf, &rec.merge_refs.len().to_string());
        for m in &rec.merge_refs {
            push_len_prefixed(&mut buf, m);
        }
    }

    push_len_prefixed(&mut buf, "tracking-refs");
    push_len_prefixed(&mut buf, &tracking_ref_records.len().to_string());
    for (ref_name, oid, symref) in tracking_ref_records {
        push_len_prefixed(&mut buf, ref_name);
        push_len_prefixed(&mut buf, oid);
        push_len_prefixed(&mut buf, symref);
    }

    sha256_hex(&buf)
}

/// 纯只读读取给定绑定仓库下的完整详细远端快照（供只读查询、写前校验与写后复读统一共用）
pub(crate) async fn read_detailed_remotes_snapshot_readonly_for_binding(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<DetailedRemotesSnapshot, AppError> {
    // 1. 枚举已配置远端列表
    let remote_args = [OsString::from("remote")];
    let remote_out = run_readonly_git_c_locale(
        runner,
        binding,
        &[],
        &remote_args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if remote_out.cancelled {
        return Err(AppError::cancelled(None, "读取远端列表已取消", None, None));
    }
    if !remote_out.success {
        return Err(remote_out.to_git_error(
            &format!(
                "读取已配置远端列表（git remote）失败: {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }
    let mut remote_names: Vec<String> = String::from_utf8_lossy(&remote_out.stdout)
        .lines()
        .map(|l| l.trim_end_matches('\r').trim())
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();
    remote_names.sort();
    remote_names.dedup();

    if remote_names.is_empty() {
        return Ok(DetailedRemotesSnapshot {
            remotes: Vec::new(),
            fetch_refspecs_by_remote: HashMap::new(),
            has_non_utf8_fetch_refspec_by_remote: HashMap::new(),
            non_local_remote_config_sources_by_remote: HashMap::new(),
            url_rewrite_rules: Vec::new(),
            empty_url_resets_previous: true,
        });
    }

    // 2. 单次读取全源有效配置（保留 scope、origin 与出现顺序）并探测空 URL 重置版本语义
    let empty_url_resets_previous = probe_git_empty_url_resets_previous(runner, binding).await?;
    let cfg_args = [
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--show-origin"),
        OsString::from("--show-scope"),
        OsString::from("--list"),
        OsString::from("--null"),
    ];
    let cfg_out =
        run_readonly_git_c_locale(runner, binding, &[], &cfg_args, None, READONLY_GIT_TIMEOUT)
            .await?;
    if cfg_out.cancelled {
        return Err(AppError::cancelled(None, "读取远端配置已取消", None, None));
    }
    if !cfg_out.success {
        return Err(cfg_out.to_git_error(
            &format!(
                "读取仓库有效配置（git config --list）失败: {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }
    let parsed_cfg =
        parse_scoped_remotes_config_null(&cfg_out.stdout, binding, empty_url_resets_previous)?;
    let fetch_refspecs_by_remote =
        parse_remote_fetch_refspecs_from_config_null(&parsed_cfg.plain_kv_null_bytes);

    // 3. 枚举本地分支与远端追踪分支（带 objectname 与 symref，按有效 fetch refspec 准确归属，绝不触碰 refs/tags/*）
    let ref_args = [
        OsString::from("for-each-ref"),
        OsString::from("--sort=refname"),
        OsString::from("--format=%(refname)%00%(objectname)%00%(symref)"),
        OsString::from("refs/heads"),
        OsString::from("refs/remotes"),
    ];
    let ref_out =
        run_readonly_git_c_locale(runner, binding, &[], &ref_args, None, READONLY_GIT_TIMEOUT)
            .await?;
    if ref_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "读取远端追踪分支已取消",
            None,
            None,
        ));
    }
    if !ref_out.success {
        return Err(ref_out.to_git_error(
            &format!(
                "读取本地与远端追踪引用失败: {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }

    let mut remotes_by_len_desc = remote_names.clone();
    remotes_by_len_desc.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let mut existing_local_branches: BTreeSet<String> = BTreeSet::new();
    let mut tracking_by_remote: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // 指纹同时记录归属该远端的全部 tracking refs（含直接引用 OID 与符号引用目标），确保引用变化立即刷新指纹
    let mut tracking_fp_records_by_remote: BTreeMap<String, Vec<(String, String, String)>> =
        BTreeMap::new();

    for raw_line in ref_out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut cols = line.splitn(3, |&b| b == 0);
        let (Some(ref_bytes), Some(oid_bytes), Some(sym_bytes)) =
            (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let ref_name = String::from_utf8_lossy(ref_bytes);
        let oid = String::from_utf8_lossy(oid_bytes).to_ascii_lowercase();
        let symref = String::from_utf8_lossy(sym_bytes);

        if let Some(local_short) = ref_name.strip_prefix("refs/heads/") {
            if symref.is_empty() {
                existing_local_branches.insert(local_short.to_string());
            }
        } else if let Some(remote_short) = ref_name.strip_prefix("refs/remotes/") {
            // W4A-R1-P1-02：复用基于有效 fetch refspec 的既有归属逻辑 `resolve_remote_tracking_metadata_for_ref`
            let (owner_opt, _trackable) = resolve_remote_tracking_metadata_for_ref(
                &ref_name,
                remote_short,
                &remotes_by_len_desc,
                &fetch_refspecs_by_remote,
            );
            if let Some(owner) = owner_opt {
                if remote_names.binary_search(&owner).is_ok() {
                    let symref_record = if symref.is_empty() {
                        String::new()
                    } else {
                        // W4A-R4-P0-01：对符号引用同步经 `git symbolic-ref -q --no-recurse` 采集直连第一跳目标，
                        // 天然兼容 files 与 reftable 并在指纹中感知中间跳变化
                        match read_symref_direct_target_readonly(runner, binding, &ref_name).await?
                        {
                            Some(direct) if direct != symref.as_ref() => {
                                format!("{direct}->{symref}")
                            }
                            _ => symref.to_string(),
                        }
                    };
                    tracking_fp_records_by_remote
                        .entry(owner.clone())
                        .or_default()
                        .push((ref_name.to_string(), oid, symref_record));
                    if symref.is_empty() {
                        tracking_by_remote
                            .entry(owner)
                            .or_default()
                            .push(remote_short.to_string());
                    }
                }
            }
        }
    }

    let mut upstream_by_remote: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut branch_fp_by_remote: BTreeMap<String, Vec<BranchRemoteFingerprintRecord>> =
        BTreeMap::new();
    let mut non_local_branch_sources_by_remote: HashMap<String, BTreeSet<String>> = HashMap::new();

    // 汇总全部已存在本地分支及配置中声明了 remote/pushRemote 的分支，确保三角工作流与孤立分支配置均纳入指纹
    let mut all_candidate_branches: BTreeSet<String> = existing_local_branches.clone();
    for b in parsed_cfg.branch_remotes.keys() {
        all_candidate_branches.insert(b.clone());
    }
    for b in parsed_cfg.branch_push_remotes.keys() {
        all_candidate_branches.insert(b.clone());
    }

    for branch_name in &all_candidate_branches {
        let branch_exists = existing_local_branches.contains(branch_name);
        let remote_entry = parsed_cfg.branch_remotes.get(branch_name);
        let push_remote_entry = parsed_cfg.branch_push_remotes.get(branch_name);
        let remote_name_opt = remote_entry.map(|(v, _, _)| v.clone());
        let push_remote_opt = push_remote_entry.map(|(v, _, _)| v.clone());
        let merge_refs = parsed_cfg
            .branch_merges
            .get(branch_name)
            .cloned()
            .unwrap_or_default();

        if let Some((remote_name, scope, editable)) = remote_entry {
            if branch_exists {
                upstream_by_remote
                    .entry(remote_name.clone())
                    .or_default()
                    .push(branch_name.clone());
            }
            if !editable {
                non_local_branch_sources_by_remote
                    .entry(remote_name.clone())
                    .or_default()
                    .insert(scope.clone());
            }
            let association_kind = if push_remote_opt.as_deref() == Some(remote_name.as_str()) {
                "upstream_and_push"
            } else {
                "upstream_only"
            };
            branch_fp_by_remote
                .entry(remote_name.clone())
                .or_default()
                .push(BranchRemoteFingerprintRecord {
                    branch_name: branch_name.clone(),
                    branch_exists,
                    association_kind,
                    configured_remote: remote_name_opt.clone(),
                    configured_push_remote: push_remote_opt.clone(),
                    merge_refs: merge_refs.clone(),
                });
        }

        if let Some((push_remote, scope, editable)) = push_remote_entry {
            if !editable {
                non_local_branch_sources_by_remote
                    .entry(push_remote.clone())
                    .or_default()
                    .insert(scope.clone());
            }
            // 若某本地分支将 pushRemote 指向另一远端（三角工作流），单独以 `push_only` 纳入该远端指纹
            if remote_name_opt.as_deref() != Some(push_remote.as_str()) {
                branch_fp_by_remote
                    .entry(push_remote.clone())
                    .or_default()
                    .push(BranchRemoteFingerprintRecord {
                        branch_name: branch_name.clone(),
                        branch_exists,
                        association_kind: "push_only",
                        configured_remote: remote_name_opt.clone(),
                        configured_push_remote: push_remote_opt.clone(),
                        merge_refs: merge_refs.clone(),
                    });
            }
        }
    }
    for list in upstream_by_remote.values_mut() {
        list.sort();
        list.dedup();
    }
    for list in branch_fp_by_remote.values_mut() {
        list.sort();
        list.dedup();
    }

    // 4. 逐远端组装有效 Fetch/Push URL（保留无损原始字节与脱敏展示文本）、来源条目、继承状态与配置指纹
    let mut detailed_remotes = Vec::with_capacity(remote_names.len());
    for name in remote_names {
        let raw_fetch_url_bytes =
            read_remote_url_bytes_readonly(runner, binding, &name, false).await?;
        // W4A-R1-P1-03 / P1-06：无论是否继承，始终通过 `git remote get-url --all --push` 采集无损原始字节生效 Push URL（兼容 pushInsteadOf 与非 UTF-8 路径）
        let raw_push_url_bytes =
            read_remote_url_bytes_readonly(runner, binding, &name, true).await?;
        let raw_fetch_urls: Vec<String> = raw_fetch_url_bytes
            .iter()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect();
        let raw_push_urls: Vec<String> = raw_push_url_bytes
            .iter()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect();

        let raw_url_items = parsed_cfg
            .url_entries
            .get(&name)
            .cloned()
            .unwrap_or_default();
        let raw_push_items = parsed_cfg
            .push_url_entries
            .get(&name)
            .cloned()
            .unwrap_or_default();
        let all_raw_url_items = parsed_cfg
            .all_url_items_raw
            .get(&name)
            .cloned()
            .unwrap_or_default();
        let all_raw_push_items = parsed_cfg
            .all_push_url_items_raw
            .get(&name)
            .cloned()
            .unwrap_or_default();
        let push_url_inherited = raw_push_items.is_empty();
        let has_non_local_pushurl = parsed_cfg
            .has_non_local_pushurl
            .get(&name)
            .copied()
            .unwrap_or(false);
        let non_local_config_sources: Vec<String> = parsed_cfg
            .non_local_remote_sources
            .get(&name)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        let non_local_branch_association_sources: Vec<String> = non_local_branch_sources_by_remote
            .get(&name)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();

        let mut has_redacted_credentials = false;
        let fetch_urls: Vec<String> = raw_fetch_urls
            .iter()
            .map(|url| {
                let (sanitized, redacted) = sanitize_remote_url_for_display(url);
                has_redacted_credentials |= redacted;
                sanitized
            })
            .collect();
        let push_urls: Vec<String> = raw_push_urls
            .iter()
            .map(|url| {
                let (sanitized, redacted) = sanitize_remote_url_for_display(url);
                has_redacted_credentials |= redacted;
                sanitized
            })
            .collect();

        let fetch_url_entries: Vec<DetailedRemoteUrlEntry> = raw_url_items
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let (display_url, redacted) = sanitize_remote_url_for_display(&item.raw_value);
                has_redacted_credentials |= redacted;
                DetailedRemoteUrlEntry {
                    entry_id: compute_url_entry_id(&name, "fetch", item, idx),
                    raw_value: item.raw_value.clone(),
                    raw_bytes: item.raw_bytes.clone(),
                    display_url,
                    has_redacted_credentials: redacted,
                    source_scope: item.scope.clone(),
                    canonical_origin: item.canonical_origin.clone(),
                    editable: item.editable,
                    local_physical_index: item.local_physical_index,
                }
            })
            .collect();

        let push_url_entries: Vec<DetailedRemoteUrlEntry> = raw_push_items
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let (display_url, redacted) = sanitize_remote_url_for_display(&item.raw_value);
                has_redacted_credentials |= redacted;
                DetailedRemoteUrlEntry {
                    entry_id: compute_url_entry_id(&name, "push", item, idx),
                    raw_value: item.raw_value.clone(),
                    raw_bytes: item.raw_bytes.clone(),
                    display_url,
                    has_redacted_credentials: redacted,
                    source_scope: item.scope.clone(),
                    canonical_origin: item.canonical_origin.clone(),
                    editable: item.editable,
                    local_physical_index: item.local_physical_index,
                }
            })
            .collect();

        let fetch_refspecs = parsed_cfg
            .fetch_refspecs
            .get(&name)
            .cloned()
            .unwrap_or_default();
        let push_refspecs = parsed_cfg
            .push_refspecs
            .get(&name)
            .cloned()
            .unwrap_or_default();
        let tracking_branches = tracking_by_remote.remove(&name).unwrap_or_default();
        let upstream_local_branches = upstream_by_remote.remove(&name).unwrap_or_default();
        let branch_fp = branch_fp_by_remote.remove(&name).unwrap_or_default();
        let mut tracking_fp = tracking_fp_records_by_remote
            .remove(&name)
            .unwrap_or_default();
        tracking_fp.sort();

        let config_fingerprint = compute_remote_config_fingerprint(
            &name,
            &raw_fetch_url_bytes,
            &raw_push_url_bytes,
            push_url_inherited,
            &fetch_url_entries,
            &push_url_entries,
            &all_raw_url_items,
            &all_raw_push_items,
            &fetch_refspecs,
            &push_refspecs,
            parsed_cfg.mirror_values.get(&name).map(String::as_str),
            parsed_cfg.tag_opt_values.get(&name).map(String::as_str),
            parsed_cfg.remote_push_default.as_deref(),
            &non_local_config_sources,
            &branch_fp,
            &tracking_fp,
        );

        let entry = RemoteEntry {
            name,
            fetch_urls,
            push_urls,
            push_url_inherited,
            has_redacted_credentials,
            fetch_url_entries: fetch_url_entries
                .iter()
                .map(DetailedRemoteUrlEntry::to_public)
                .collect(),
            push_url_entries: push_url_entries
                .iter()
                .map(DetailedRemoteUrlEntry::to_public)
                .collect(),
            config_fingerprint,
            tracking_branches,
            upstream_local_branches,
        };

        let all_fetch_url_slots: Vec<RawRemoteUrlConfigSlot> = all_raw_url_items
            .iter()
            .map(|item| RawRemoteUrlConfigSlot {
                scope: item.scope.clone(),
                canonical_origin: item.canonical_origin.clone(),
                raw_value: item.raw_value.clone(),
                raw_bytes: item.raw_bytes.clone(),
                is_empty_reset: item.is_empty_reset,
                editable: item.editable,
                local_physical_index: item.local_physical_index,
            })
            .collect();
        let all_push_url_slots: Vec<RawRemoteUrlConfigSlot> = all_raw_push_items
            .iter()
            .map(|item| RawRemoteUrlConfigSlot {
                scope: item.scope.clone(),
                canonical_origin: item.canonical_origin.clone(),
                raw_value: item.raw_value.clone(),
                raw_bytes: item.raw_bytes.clone(),
                is_empty_reset: item.is_empty_reset,
                editable: item.editable,
                local_physical_index: item.local_physical_index,
            })
            .collect();

        detailed_remotes.push(DetailedRemoteSnapshot {
            entry,
            raw_effective_fetch_urls: raw_fetch_urls,
            raw_effective_push_urls: raw_push_urls,
            raw_effective_fetch_url_bytes: raw_fetch_url_bytes,
            raw_effective_push_url_bytes: raw_push_url_bytes,
            fetch_url_entries,
            push_url_entries,
            all_fetch_url_slots,
            all_push_url_slots,
            has_non_local_pushurl,
            non_local_config_sources,
            non_local_branch_association_sources,
        });
    }

    let non_local_remote_config_sources_by_remote = parsed_cfg
        .non_local_remote_sources
        .into_iter()
        .map(|(k, set)| (k, set.into_iter().collect()))
        .collect();

    Ok(DetailedRemotesSnapshot {
        remotes: detailed_remotes,
        fetch_refspecs_by_remote,
        has_non_utf8_fetch_refspec_by_remote: parsed_cfg.has_non_utf8_fetch,
        non_local_remote_config_sources_by_remote,
        url_rewrite_rules: parsed_cfg.url_rewrite_rules,
        empty_url_resets_previous,
    })
}

/// 纯只读读取给定绑定仓库下的完整对外远端元数据列表（供只读查询命令与写后复读共用）
pub(crate) async fn read_remotes_snapshot_readonly_for_binding(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<Vec<RemoteEntry>, AppError> {
    let detailed = read_detailed_remotes_snapshot_readonly_for_binding(runner, binding).await?;
    Ok(detailed.remotes.into_iter().map(|r| r.entry).collect())
}

/// 纯只读列出当前仓库已配置的全部远端（默认共享环境）
pub async fn list_remotes(
    handle: &RepoHandle,
    request: RemoteListRequest,
) -> Result<RemoteListResponse, AppError> {
    list_remotes_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读列出当前仓库全部远端
pub async fn list_remotes_with_env(
    handle: &RepoHandle,
    request: RemoteListRequest,
    env_state: &EnvFixState,
) -> Result<RemoteListResponse, AppError> {
    let session_token = handle.session_token();
    list_remotes_for_session_with_env(handle, &session_token, request, env_state).await
}

/// 在调用方传入的不可变 `RepoSessionToken` 约束下纯只读列出当前仓库全部远端（12D.2）
pub async fn list_remotes_for_session_with_env(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RemoteListRequest,
    env_state: &EnvFixState,
) -> Result<RemoteListResponse, AppError> {
    validate_remote_list_request(&request)?;
    validate_handle_repo_id(handle, &request.repo_id)?;
    verify_active_repo_session(handle, session_token, "list_remotes")?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        verify_active_repo_session(handle, session_token, "list_remotes")?;
        let before_versions = handle.current_versions();
        // W4A-R5-P1-03：仅核验物理仓库身份与路径绑定并使用已发布版本，绝不无条件调用 `handle.refresh_snapshot(None)`
        // 触发完整 `git status`（防止 Git 2.40–2.44 `blob:none` 部分克隆中重命名检测隐式拉取缺失对象写入本地 ODB）
        handle.verify_live_worktree_identity_async(None).await?;
        let (_live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
        verify_active_repo_session(handle, session_token, "list_remotes")?;

        let remotes = read_remotes_snapshot_readonly_for_binding(&runner, &binding).await?;

        handle.verify_live_worktree_identity_async(None).await?;
        let (_after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
        let after_versions = handle.current_versions();
        verify_active_repo_session(handle, session_token, "list_remotes")?;

        if after_binding != binding || after_versions != before_versions {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "读取仓库 '{}' 远端列表期间仓库状态发生并发变更",
                    handle.repo_id()
                ),
            ));
        }

        return Ok(RemoteListResponse {
            repo_id: handle.repo_id().to_string(),
            state_version: before_versions.0,
            remotes,
        });
    }

    Err(make_stale_state_error(
        handle,
        format!(
            "读取仓库 '{}' 远端列表期间仓库状态持续不稳定",
            handle.repo_id()
        ),
    ))
}
