//! 本地可信克隆基线采集：HEAD 树 blob、远端 URL、配置审计与只读索引模型。

use super::clone_crypto::sha256_bytes_hex;
use super::clone_git_files::{
    is_valid_git_ref_bytes, verify_open_git_binary_trailing_sha1_and_sha256_sync,
};
use super::clone_interrupted::parse_clone_tracked_index_blobs_z;
use super::clone_manifest::TrackedIndexBlob;
use super::clone_staging::CloneStagingContext;
use super::ignored_tree_check::is_valid_git_oid_hex;
use super::write_support::path_for_git_env;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::platform;
use crate::platform::{AuthMode, PathResolutionMode};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;

/// 无 `StagingContentManifest` 时完全基于本地可信证据派生的克隆内容清单（RES-R2-P0-03 / NARROW-P0-05 / NARROW-P1-06）：
/// - 绝不发起任何远端访问（彻底移除 `ls-remote`）；
/// - 通过本地 `.git/config`、`.git/HEAD`、`show-ref --head`、`symbolic-ref`、`fsck --full --strict --no-progress`、
///   `rev-list --objects --all`、pack/idx 成对性以及 `ls-files -s -z == ls-tree -r -z HEAD` 为每一个待删条目提供独立可信的本地归属证据。
#[derive(Debug, Clone)]
pub(super) struct LocalTrustedCloneInventory {
    pub(super) config_sha256: String,
    pub(super) origin_url: String,
    pub(super) head_sha256: String,
    pub(super) head_oid: Option<String>,
    /// 经本地一致性校验确认的全部权威引用（`refs/heads/<head_branch>`、`refs/remotes/origin/*`、`refs/remotes/origin/HEAD`、`refs/tags/*`）
    pub(super) verified_refs: HashMap<String, String>,
    /// 可选的 `refs/remotes/origin/HEAD` 符号引用目标（如 `refs/remotes/origin/main`）
    pub(super) origin_head_symref_target: Option<String>,
    /// 经 `fsck --full --strict --no-progress` 与成对校验确认的 pack 主干集合（`pack-<oid>`）
    pub(super) paired_pack_stems: HashSet<String>,
    /// 经 `rev-list --objects --all` 确认可达的全部对象 OID（用于校验任何松散对象与 `packed-refs` peeled OID 归属）
    pub(super) verified_reachable_oids: HashSet<String>,
    /// 可达松散对象可能落入的两字符十六进制分片目录集合
    pub(super) reachable_object_shards: HashSet<String>,
    /// 若 `.git/index` 存在：已核验 `ls-files -s -z == ls-tree -r -z HEAD` 并锁定 `.git/index` 自身 SHA-256
    pub(super) index_sha256: Option<String>,
    pub(super) verified_head_tree_files: HashMap<Vec<u8>, TrackedIndexBlob>,
    pub(super) verified_head_tree_dirs: HashSet<Vec<u8>>,
}

/// 校验 `.git/config` 仅含全新 `git clone` 标准初始化配置键，并在存在预期远端 URL 时比对 `remote.origin.url` 归属（RES-R1-P0-03 / RES-R2-P0-03）
#[derive(Debug, Clone, Default)]
pub(super) struct CloneGitConfigAudit {
    pub(super) config_valid: bool,
    pub(super) bound_to_expected_remote: bool,
    pub(super) observed_remote_url: Option<String>,
    pub(super) config_sha256: Option<String>,
    pub(super) local_inventory: Option<LocalTrustedCloneInventory>,
}

/// 构造针对克隆暂存仓 `.git` 目录的只读辅助 Git 命令（`cwd` 严格锁定为 `ctx.clone_work_dir` 以满足隔离环境与 cwd 审计）
pub(super) fn build_clone_staging_readonly_git_cmd(
    runner: &ProcessRunner,
    ctx: &CloneStagingContext,
    args: &[OsString],
) -> std::process::Command {
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.clone_work_dir),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env(
        "GIT_DIR",
        path_for_git_env(&ctx.clone_work_dir.join(".git")),
    );
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    cmd
}

/// 解析 `git ls-tree -r -z <oid>` 输出为精确树对象 `(mode, oid)` 映射（拒绝 gitlink 与非 blob 条目）
fn parse_clone_head_tree_blobs_z(stdout: &[u8]) -> Option<HashMap<Vec<u8>, TrackedIndexBlob>> {
    let mut tree_files: HashMap<Vec<u8>, TrackedIndexBlob> = HashMap::new();
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let tab_idx = record.iter().position(|&b| b == b'\t')?;
        let meta = &record[..tab_idx];
        let raw_path = &record[tab_idx + 1..];
        if raw_path.is_empty() {
            return None;
        }
        let mut meta_parts = meta.split(|&b| b == b' ');
        let mode_bytes = meta_parts.next()?;
        let kind_bytes = meta_parts.next()?;
        let oid_bytes = meta_parts.next()?;
        if meta_parts.next().is_some() || kind_bytes != b"blob" {
            return None;
        }
        let mode_str = std::str::from_utf8(mode_bytes).ok()?;
        let mode = u32::from_str_radix(mode_str, 8).ok()?;
        if mode == 0o160000 {
            return None;
        }
        let oid_str = std::str::from_utf8(oid_bytes).ok()?;
        if !matches!(oid_str.len(), 40 | 64) || !oid_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        tree_files.insert(
            raw_path.to_vec(),
            TrackedIndexBlob {
                mode,
                oid: oid_str.to_ascii_lowercase(),
            },
        );
    }
    Some(tree_files)
}

/// 在无 `StagingContentManifest` 时完全基于本地证据构建可信克隆内容清单（零远端访问，NARROW-P0-05 / NARROW-P1-06）：
/// - 校验 `.git/HEAD`、`show-ref --head` 与本地/origin 引用一致性；
/// - 执行 `fsck --full --strict --no-progress` 禁止任何 dangling/unreachable/missing/corrupt 对象；
/// - 采集 `rev-list --objects --all` 可达对象集合与 `.git/objects/pack` 严格成对主干；
/// - 若存在 `.git/index`，强制核验 `ls-files -s -z == ls-tree -r -z HEAD` 并锁定 `.git/index` SHA-256。
pub(super) async fn derive_local_trusted_clone_inventory_async(
    ctx: &CloneStagingContext,
    runner: &ProcessRunner,
    config_sha256: String,
    origin_url: String,
    allow_partial_unborn_head: bool,
) -> Option<LocalTrustedCloneInventory> {
    // 1. 读取并校验 `.git/HEAD`
    let head_path = ctx.clone_work_dir.join(".git").join("HEAD");
    let head_meta = fs::symlink_metadata(&head_path).ok()?;
    if head_meta.file_type().is_symlink() || !head_meta.is_file() || head_meta.len() > 512 {
        return None;
    }
    let head_bytes = platform::read_regular_file_nonblocking(&head_path).ok()?;
    if !is_valid_git_ref_bytes(&head_bytes) {
        return None;
    }
    let head_sha256 = sha256_bytes_hex(&head_bytes);
    let head_trimmed = std::str::from_utf8(head_bytes.trim_ascii()).ok()?;
    let head_sym_branch: Option<&str> = if let Some(rest) = head_trimmed.strip_prefix("ref:") {
        let target = rest.trim();
        let branch = target.strip_prefix("refs/heads/")?;
        if branch.is_empty() || branch.contains("..") {
            return None;
        }
        Some(branch)
    } else {
        None
    };

    // 2. 纯本地读取全部引用（零远端访问）并执行全新克隆引用一致性校验
    let show_ref_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("show-ref"),
        OsString::from("--head"),
    ];
    let show_ref_cmd = build_clone_staging_readonly_git_cmd(runner, ctx, &show_ref_args);
    let show_ref_out = runner
        .run_command(show_ref_cmd, None, Some(AUX_GIT_TIMEOUT))
        .await
        .ok()?;
    if show_ref_out.timed_out || show_ref_out.cancelled {
        return None;
    }
    let empty_show_ref = show_ref_out.status_code == Some(1)
        && show_ref_out.stdout.is_empty()
        && show_ref_out.stderr.is_empty();
    if !show_ref_out.success && !empty_show_ref {
        return None;
    }

    let mut head_oid: Option<String> = None;
    let mut origin_head_oid: Option<String> = None;
    let mut local_heads: HashMap<String, String> = HashMap::new();
    let mut origin_heads: HashMap<String, String> = HashMap::new();
    let mut tag_refs: HashMap<String, String> = HashMap::new();
    let mut verified_refs: HashMap<String, String> = HashMap::new();

    for line in show_ref_out.stdout_lossy().lines() {
        let trimmed = line.trim_end_matches('\r').trim();
        if trimmed.is_empty() {
            continue;
        }
        let (oid_raw, refname) = trimmed.split_once(' ')?;
        let oid = oid_raw.trim().to_ascii_lowercase();
        if !is_valid_git_oid_hex(&oid) {
            return None;
        }
        if refname == "HEAD" {
            head_oid = Some(oid);
        } else if refname == "refs/remotes/origin/HEAD" {
            origin_head_oid = Some(oid.clone());
            verified_refs.insert(refname.to_string(), oid);
        } else if let Some(short) = refname.strip_prefix("refs/heads/") {
            if short.is_empty() {
                return None;
            }
            local_heads.insert(short.to_string(), oid.clone());
            verified_refs.insert(refname.to_string(), oid);
        } else if let Some(short) = refname.strip_prefix("refs/remotes/origin/") {
            if short.is_empty() {
                return None;
            }
            origin_heads.insert(short.to_string(), oid.clone());
            verified_refs.insert(refname.to_string(), oid);
        } else {
            // 拒绝任何非标准克隆引用命名空间（如 refs/stash、refs/notes/*、refs/remotes/other/*）
            let short = refname.strip_prefix("refs/tags/")?;
            if short.is_empty() {
                return None;
            }
            tag_refs.insert(short.to_string(), oid.clone());
            verified_refs.insert(refname.to_string(), oid);
        }
    }

    let index_path = ctx.clone_work_dir.join(".git").join("index");
    let index_exists = fs::symlink_metadata(&index_path).is_ok();

    if verified_refs.is_empty() {
        // 空仓克隆：必须 HEAD 为分支符号引用、无 HEAD OID、无 index
        let branch = head_sym_branch?;
        if head_oid.is_some() || index_exists {
            return None;
        }
        if let Some(exp_branch) = ctx.expected_branch.as_deref() {
            if branch != exp_branch {
                return None;
            }
        }
    } else if let Some(cur_head_oid) = head_oid.as_deref() {
        if let Some(branch) = head_sym_branch {
            if let Some(exp_branch) = ctx.expected_branch.as_deref() {
                if branch != exp_branch {
                    return None;
                }
            }
            // 新鲜 clone 仅允许创建与 HEAD 同名的唯一本地分支，且其提交必须与 origin/<branch> 完全一致
            if local_heads.len() != 1
                || local_heads.get(branch).map(String::as_str) != Some(cur_head_oid)
            {
                return None;
            }
            if origin_heads.get(branch).map(String::as_str) != Some(cur_head_oid) {
                return None;
            }
        } else {
            // Detached HEAD（例如 `git clone --branch <tag>`）：不允许任何本地分支，且 HEAD OID 必须指向某个标签
            if !local_heads.is_empty() || !head_trimmed.eq_ignore_ascii_case(cur_head_oid) {
                return None;
            }
            if let Some(exp_tag) = ctx.expected_branch.as_deref() {
                let tag_oid = tag_refs.get(exp_tag)?;
                // 标签对象可能是 annotated tag（其 peeled commit 才等于 HEAD OID），通过本地 rev-parse 校验
                let peel_args = [
                    OsString::from("--no-optional-locks"),
                    OsString::from("rev-parse"),
                    OsString::from("--verify"),
                    OsString::from(format!("{tag_oid}^{{commit}}")),
                ];
                let peel_cmd = build_clone_staging_readonly_git_cmd(runner, ctx, &peel_args);
                let peel_out = runner
                    .run_command(peel_cmd, None, Some(AUX_GIT_TIMEOUT))
                    .await
                    .ok()?;
                if !peel_out.success
                    || peel_out.stdout_lossy().trim().to_ascii_lowercase() != cur_head_oid
                {
                    return None;
                }
            } else if tag_refs.is_empty() {
                return None;
            }
        }
    } else if allow_partial_unborn_head && local_heads.is_empty() && !index_exists {
        // 仅活跃中断会话：允许远端引用已写入但本地 HEAD/refs/heads 尚未落盘的极短中间状态
        head_sym_branch?;
    } else {
        return None;
    }

    // 校验 `refs/remotes/origin/HEAD` 符号引用（若存在）指向合法且同 OID 的 `refs/remotes/origin/*`
    let origin_head_symref_target = if let Some(expected_oh_oid) = origin_head_oid.as_deref() {
        let sym_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("symbolic-ref"),
            OsString::from("--quiet"),
            OsString::from("refs/remotes/origin/HEAD"),
        ];
        let sym_cmd = build_clone_staging_readonly_git_cmd(runner, ctx, &sym_args);
        let sym_out = runner
            .run_command(sym_cmd, None, Some(AUX_GIT_TIMEOUT))
            .await
            .ok()?;
        if sym_out.success {
            let target = sym_out.stdout_lossy().trim().to_string();
            if !target.starts_with("refs/remotes/origin/")
                || verified_refs.get(&target).map(String::as_str) != Some(expected_oh_oid)
            {
                return None;
            }
            Some(target)
        } else {
            None
        }
    } else {
        None
    };

    // 3. 本地完整对象库完整性与可达性审计：拒绝任何 dangling / unreachable / missing / corrupt 外来对象或外来 pack
    let fsck_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("fsck"),
        OsString::from("--full"),
        OsString::from("--strict"),
        OsString::from("--no-progress"),
    ];
    let fsck_cmd = build_clone_staging_readonly_git_cmd(runner, ctx, &fsck_args);
    let fsck_out = runner
        .run_command(fsck_cmd, None, Some(AUX_GIT_TIMEOUT))
        .await
        .ok()?;
    if !fsck_out.success || fsck_out.timed_out || fsck_out.cancelled {
        return None;
    }
    let combined_lower =
        format!("{}\n{}", fsck_out.stdout_lossy(), fsck_out.stderr_lossy()).to_ascii_lowercase();
    for forbidden in [
        "dangling ",
        "unreachable ",
        "missing ",
        "corrupt",
        "error:",
        "fatal:",
        "bad ",
        "invalid ",
    ] {
        if combined_lower.contains(forbidden) {
            return None;
        }
    }

    // 4. 校验 `.git/objects/pack` 下仅含严格成对的 `pack-*.pack` / `.idx` 与可选 `.rev`（禁止 `.bitmap` / `multi-pack-index` / `tmp_*`）
    let pack_dir = ctx.clone_work_dir.join(".git").join("objects").join("pack");
    let refs_are_empty = verified_refs.is_empty();
    let paired_pack_stems = tokio::task::spawn_blocking(move || -> Option<HashSet<String>> {
        let mut packs: HashSet<String> = HashSet::new();
        let mut idxs: HashSet<String> = HashSet::new();
        let mut revs: HashSet<String> = HashSet::new();
        match fs::symlink_metadata(&pack_dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return None;
                }
                let entries = fs::read_dir(&pack_dir).ok()?;
                for entry_res in entries {
                    let entry = entry_res.ok()?;
                    let path = entry.path();
                    let em = fs::symlink_metadata(&path).ok()?;
                    if em.file_type().is_symlink() || !em.is_file() {
                        return None;
                    }
                    let name = entry.file_name().to_str()?.to_string();
                    if let Some(stem) = name.strip_suffix(".pack") {
                        let hex = stem.strip_prefix("pack-")?;
                        if !is_valid_git_oid_hex(hex) {
                            return None;
                        }
                        packs.insert(stem.to_string());
                    } else if let Some(stem) = name.strip_suffix(".idx") {
                        let hex = stem.strip_prefix("pack-")?;
                        if !is_valid_git_oid_hex(hex) {
                            return None;
                        }
                        idxs.insert(stem.to_string());
                    } else {
                        let stem = name.strip_suffix(".rev")?;
                        let hex = stem.strip_prefix("pack-")?;
                        if !is_valid_git_oid_hex(hex) {
                            return None;
                        }
                        revs.insert(stem.to_string());
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        if packs != idxs || !revs.is_subset(&packs) {
            return None;
        }
        if refs_are_empty && !packs.is_empty() {
            return None;
        }
        Some(packs)
    })
    .await
    .ok()??;

    // 5. 采集经本地 `rev-list --objects --all` 确认可达的全部对象 OID（空仓时为空集，绝不允许任何松散对象）
    let mut verified_reachable_oids: HashSet<String> = HashSet::new();
    let mut reachable_object_shards: HashSet<String> = HashSet::new();
    if !verified_refs.is_empty() {
        let rev_list_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("rev-list"),
            OsString::from("--objects"),
            OsString::from("--all"),
        ];
        let rev_list_cmd = build_clone_staging_readonly_git_cmd(runner, ctx, &rev_list_args);
        let rev_list_out = runner
            .run_command(rev_list_cmd, None, Some(AUX_GIT_TIMEOUT))
            .await
            .ok()?;
        if !rev_list_out.success || rev_list_out.timed_out || rev_list_out.cancelled {
            return None;
        }
        for line in rev_list_out.stdout_lossy().lines() {
            let trimmed = line.trim_end_matches('\r');
            if trimmed.is_empty() {
                continue;
            }
            let oid_raw = trimmed.split(' ').next()?;
            let oid = oid_raw.to_ascii_lowercase();
            if !is_valid_git_oid_hex(&oid) {
                return None;
            }
            reachable_object_shards.insert(oid[..2].to_string());
            verified_reachable_oids.insert(oid);
        }
    }

    // 6. 若存在 `.git/index`，强制核验 `ls-files -s -z == ls-tree -r -z HEAD` 并锁定 `.git/index` SHA-256
    let mut index_sha256: Option<String> = None;
    let mut verified_head_tree_files: HashMap<Vec<u8>, TrackedIndexBlob> = HashMap::new();
    let mut verified_head_tree_dirs: HashSet<Vec<u8>> = HashSet::new();
    if index_exists {
        let cur_head_oid = head_oid.as_deref()?;
        let index_path_for_hash = index_path.clone();
        let computed_idx_sha = tokio::task::spawn_blocking(move || -> Option<String> {
            let meta = fs::symlink_metadata(&index_path_for_hash).ok()?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return None;
            }
            let mut f = fs::File::open(&index_path_for_hash).ok()?;
            let len = f.metadata().ok()?.len();
            verify_open_git_binary_trailing_sha1_and_sha256_sync(&mut f, len, 32, b"DIRC", false)
        })
        .await
        .ok()??;

        let ls_files_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("color.ui=false"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("ls-files"),
            OsString::from("-s"),
            OsString::from("-z"),
        ];
        let mut ls_files_cmd = build_clone_staging_readonly_git_cmd(runner, ctx, &ls_files_args);
        ls_files_cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.clone_work_dir));
        let ls_files_out = runner
            .run_command(ls_files_cmd, None, Some(AUX_GIT_TIMEOUT))
            .await
            .ok()?;
        if !ls_files_out.success || ls_files_out.timed_out || ls_files_out.cancelled {
            return None;
        }
        let (idx_files, idx_dirs) = parse_clone_tracked_index_blobs_z(&ls_files_out.stdout)?;

        let ls_tree_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("color.ui=false"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("ls-tree"),
            OsString::from("-r"),
            OsString::from("-z"),
            OsString::from(cur_head_oid),
        ];
        let ls_tree_cmd = build_clone_staging_readonly_git_cmd(runner, ctx, &ls_tree_args);
        let ls_tree_out = runner
            .run_command(ls_tree_cmd, None, Some(AUX_GIT_TIMEOUT))
            .await
            .ok()?;
        if !ls_tree_out.success || ls_tree_out.timed_out || ls_tree_out.cancelled {
            return None;
        }
        let head_tree_files = parse_clone_head_tree_blobs_z(&ls_tree_out.stdout)?;
        // 严禁外部向暂存仓 `.git/index` 暂存任何非 HEAD 树条目或修改 mode/oid
        if idx_files != head_tree_files {
            return None;
        }
        index_sha256 = Some(computed_idx_sha);
        verified_head_tree_files = idx_files;
        verified_head_tree_dirs = idx_dirs;
    }

    Some(LocalTrustedCloneInventory {
        config_sha256,
        origin_url,
        head_sha256,
        head_oid,
        verified_refs,
        origin_head_symref_target,
        paired_pack_stems,
        verified_reachable_oids,
        reachable_object_shards,
        index_sha256,
        verified_head_tree_files,
        verified_head_tree_dirs,
    })
}

pub(super) fn clone_remote_urls_match(actual_url: &str, expected_url: &str) -> bool {
    let a = actual_url.trim();
    let b = expected_url.trim();
    if a == b {
        return true;
    }
    fn strip_file(s: &str) -> &str {
        s.strip_prefix("file://")
            .unwrap_or(s)
            .trim_end_matches('/')
            .trim_end_matches('\\')
    }
    let a_stripped = strip_file(a);
    let b_stripped = strip_file(b);
    if a_stripped == b_stripped {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a_stripped), fs::canonicalize(b_stripped)) {
        if ca == cb {
            return true;
        }
    }
    false
}

pub(super) fn is_allowed_fresh_clone_config_key(key_lower: &str) -> bool {
    key_lower.starts_with("core.")
        || key_lower.starts_with("remote.origin.")
        || (key_lower.starts_with("branch.")
            && (key_lower.ends_with(".remote") || key_lower.ends_with(".merge")))
        || key_lower.starts_with("extensions.")
        || key_lower.starts_with("submodule.")
        || key_lower.starts_with("lfs.")
        || key_lower == "init.defaultbranch"
}
