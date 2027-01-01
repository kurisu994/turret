//! 仓库根 `.gitignore` 规则安全追加引擎：支持精确路径/扩展名/目录、特殊字符转义、去重、CRLF 保持、CAS 原子防覆盖替换（P0-06）、同 inode 篡改校验（P0-N03）、句柄绑定清理（P1-07 / P2-N02）、必填目标类型与规则绑定（P1-08）、二读后取消复核（P1-09）及大小写别名/物理节点已跟踪保护（P1-N03）

use super::discard_guard::{
    ensure_symlink_stays_within_worktree, reject_tracked_path_case_alias_or_physical_collision,
    PinnedWorktreeAncestorChain,
};
use super::discard_index::read_discard_authoritative_view;
use super::stage_paths_guard::validate_single_write_path;
use super::write_support::{
    check_cancelled, ensure_no_external_index_lock, verify_request_repo_id,
    verify_write_context_identity_async,
};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::ipc::{AppError, AppendGitignoreRequest, AppendGitignoreResponse, IgnoreRuleMode};
use crate::ipc_m12::validate_append_gitignore_request;
use crate::platform::{self, FileIdentity, PinnedDirectoryHandle, PlatformTarget};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteOpRequest};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 测试专用：在读取 `.gitignore` 旧内容并写入临时文件之后、二次读取之前触发的同步钩子
#[cfg(test)]
pub(super) type GitignoreBeforeReplaceHook = Box<dyn FnOnce() + Send + 'static>;

/// 测试专用：覆盖 `.gitignore` 二读前与二读后/原子提交前的双屏障钩子集合（P0-06 / P0-N03 / P1-07 / P1-09）
#[cfg(test)]
#[derive(Default)]
pub(super) struct GitignoreTestHooks {
    /// 临时文件写完刷盘之后、二次读取 `.gitignore` 之前触发
    pub(super) before_reread: Option<Box<dyn FnOnce() + Send + 'static>>,
    /// 二次读取 `.gitignore` 完成之后、原子 CAS 提交紧邻前触发（用于注入二读后并发改写、同 inode 篡改或提交瞬间取消）
    pub(super) after_reread_before_commit: Option<Box<dyn FnOnce() + Send + 'static>>,
}

#[cfg(not(test))]
#[derive(Default)]
struct GitignoreTestHooks {
    before_reread: Option<Box<dyn FnOnce() + Send + 'static>>,
    after_reread_before_commit: Option<Box<dyn FnOnce() + Send + 'static>>,
}

/// 锚定在已钉住目录句柄上的临时文件清理守卫：
/// 持续持有打开的 `fs::File` 句柄直至正式移交原子提交函数；异常提前退出时通过句柄安全处置（Windows 直接设 FileDispositionInfo 消除零共享泄漏，POSIX 走 swap-guard 防止按名误删他人文件，P1-07 / P2-N02）
struct PinnedTempFileCleanupGuard<'a> {
    pinned_dir: &'a PinnedDirectoryHandle,
    tmp_name: Option<String>,
    tmp_identity: FileIdentity,
    tmp_file: Option<fs::File>,
}

impl<'a> PinnedTempFileCleanupGuard<'a> {
    fn new(
        pinned_dir: &'a PinnedDirectoryHandle,
        tmp_name: String,
        tmp_identity: FileIdentity,
        tmp_file: fs::File,
    ) -> Self {
        Self {
            pinned_dir,
            tmp_name: Some(tmp_name),
            tmp_identity,
            tmp_file: Some(tmp_file),
        }
    }

    fn file_mut(&mut self) -> &mut fs::File {
        self.tmp_file
            .as_mut()
            .expect("tmp_file is present until take_for_commit")
    }

    /// 将临时文件句柄移交给原子 CAS 提交函数并解除 Drop 清理（后续由提交函数全权负责成功发布或失败清理）
    fn take_for_commit(&mut self) -> fs::File {
        self.tmp_name = None;
        self.tmp_file
            .take()
            .expect("tmp_file is present before commit")
    }
}

impl Drop for PinnedTempFileCleanupGuard<'_> {
    fn drop(&mut self) {
        if let Some(ref name) = self.tmp_name {
            let res = if let Some(file) = self.tmp_file.take() {
                self.pinned_dir
                    .dispose_open_child_file_handle(name, self.tmp_identity, file)
            } else {
                self.pinned_dir
                    .unlink_child_if_identity_matches(name, self.tmp_identity)
            };
            if let Err(err) = res {
                eprintln!(
                    "[turret-gitignore] 清理临时文件 '{}' 失败（不影响已完成的原文件保护状态，可能残留临时文件）: {err}",
                    self.pinned_dir.path().join(name).display()
                );
            }
        }
    }
}

/// 按 `.gitignore` 规则转义单个路径或模式文本中的特殊字符（`\`、`*`、`?`、`[`、`]`、尾随空格，以及行首 `#`/`!`）
fn escape_gitignore_literal(raw: &str, anchored_at_root: bool) -> String {
    let trailing_spaces = raw.bytes().rev().take_while(|&b| b == b' ').count();
    let core_len = raw.len().saturating_sub(trailing_spaces);
    let core = &raw[..core_len];

    let mut out = String::with_capacity(raw.len() + 8);
    for (idx, ch) in core.chars().enumerate() {
        let needs_escape = match ch {
            '\\' | '*' | '?' | '[' | ']' => true,
            '#' | '!' if !anchored_at_root && idx == 0 => true,
            _ => false,
        };
        if needs_escape {
            out.push('\\');
        }
        out.push(ch);
    }

    // 尾随空格在 `.gitignore` 中默认会被裁剪，逐个转义为 `\ ` 保留精确字面匹配
    for _ in 0..trailing_spaces {
        out.push_str("\\ ");
    }

    out
}

/// 按目标平台与规则粒度生成规范化的仓库根 `.gitignore` 匹配行（P1-R4-06）：
/// - Windows 路径分隔符 `\` 先归一化为 `/` 再按路径段转义特殊字面字符，绝不把目录分隔符错误转义为 `\\`；
/// - POSIX（macOS / Linux）保留 `\` 作为普通文件名字符并转义为 `\\` 以精确匹配该文件。
pub fn build_gitignore_rule_for_target(
    raw_repo_path: &str,
    mode: IgnoreRuleMode,
    is_directory: bool,
    target: PlatformTarget,
) -> Result<String, AppError> {
    if raw_repo_path.is_empty() {
        return Err(AppError::invalid_input("目标路径不能为空"));
    }
    if raw_repo_path.contains('\n') || raw_repo_path.contains('\r') {
        return Err(AppError::invalid_input(
            "包含换行符的路径无法安全写入 .gitignore 文本行规则",
        ));
    }

    let normalized_owned: String;
    let normalized_repo_path = if target == PlatformTarget::Windows {
        normalized_owned = raw_repo_path.replace('\\', "/");
        if normalized_owned.starts_with('/')
            || normalized_owned.ends_with('/')
            || normalized_owned.split('/').any(str::is_empty)
        {
            return Err(AppError::invalid_input(format!(
                "目标路径 '{raw_repo_path}' 包含非法路径分隔符或空段，无法生成 .gitignore 规则"
            )));
        }
        normalized_owned.as_str()
    } else {
        raw_repo_path
    };

    match mode {
        IgnoreRuleMode::ExactPath => {
            let escaped = escape_gitignore_literal(normalized_repo_path, true);
            if is_directory {
                Ok(format!("/{escaped}/"))
            } else {
                Ok(format!("/{escaped}"))
            }
        }
        IgnoreRuleMode::Extension => {
            if is_directory {
                return Err(AppError::invalid_input(
                    "目录不支持按扩展名忽略，请改用精确路径或目录忽略规则",
                ));
            }
            let file_name = normalized_repo_path
                .rsplit('/')
                .next()
                .unwrap_or(normalized_repo_path);
            let Some(dot_idx) = file_name.rfind('.') else {
                return Err(AppError::invalid_input(format!(
                    "文件 '{file_name}' 没有扩展名，请改用精确路径或目录忽略规则"
                )));
            };
            if dot_idx == 0 || dot_idx + 1 >= file_name.len() {
                return Err(AppError::invalid_input(format!(
                    "文件 '{file_name}' 没有有效扩展名，请改用精确路径或目录忽略规则"
                )));
            }
            let ext = &file_name[dot_idx + 1..];
            let escaped_ext = escape_gitignore_literal(ext, true);
            Ok(format!("*.{escaped_ext}"))
        }
        IgnoreRuleMode::Directory => {
            let dir_path = if is_directory {
                normalized_repo_path
            } else {
                let Some((parent, _)) = normalized_repo_path.rsplit_once('/') else {
                    return Err(AppError::invalid_input(format!(
                        "文件 '{normalized_repo_path}' 位于仓库根目录，没有所属子目录可忽略，请改用精确路径或扩展名规则"
                    )));
                };
                parent
            };
            if dir_path.is_empty() {
                return Err(AppError::invalid_input(
                    "无法忽略整个仓库根目录，请改用精确路径或扩展名规则",
                ));
            }
            let escaped_dir = escape_gitignore_literal(dir_path, true);
            Ok(format!("/{escaped_dir}/"))
        }
    }
}

/// 按当前平台与规则粒度生成规范化的仓库根 `.gitignore` 匹配行
pub fn build_gitignore_rule(
    normalized_repo_path: &str,
    mode: IgnoreRuleMode,
    is_directory: bool,
) -> Result<String, AppError> {
    build_gitignore_rule_for_target(
        normalized_repo_path,
        mode,
        is_directory,
        platform::current_platform(),
    )
}

/// 检测既有 `.gitignore` 字节内容的行尾风格（CRLF 占主导则保持 `\r\n`，否则使用 `\n`）
fn detect_gitignore_eol(existing: &[u8]) -> &'static [u8] {
    let mut total_lf = 0usize;
    let mut crlf_count = 0usize;
    for (idx, &b) in existing.iter().enumerate() {
        if b == b'\n' {
            total_lf += 1;
            if idx > 0 && existing[idx - 1] == b'\r' {
                crlf_count += 1;
            }
        }
    }
    if crlf_count > 0 && crlf_count * 2 >= total_lf {
        b"\r\n"
    } else {
        b"\n"
    }
}

/// 将规则安全追加到现有 `.gitignore` 字节内容：
/// - 逐行精确去重（已存在相同规则时不重复追加，返回 `already_present = true`）；
/// - 保持原文件 CRLF/LF 行尾风格；
/// - 原文件非空且无末尾换行时先补齐换行再追加，绝不吞掉原末行。
pub fn append_rule_to_gitignore_bytes(existing: &[u8], rule: &str) -> (Vec<u8>, bool) {
    let rule_bytes = rule.as_bytes();
    for raw_line in existing.split(|&b| b == b'\n') {
        let stripped = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if stripped == rule_bytes {
            return (existing.to_vec(), true);
        }
    }

    let eol = detect_gitignore_eol(existing);
    let mut out = Vec::with_capacity(existing.len() + rule_bytes.len() + eol.len() * 2);
    out.extend_from_slice(existing);

    if !existing.is_empty() && !existing.ends_with(b"\n") {
        out.extend_from_slice(eol);
    }
    out.extend_from_slice(rule_bytes);
    out.extend_from_slice(eol);

    (out, false)
}

/// 钉住读取到的 `.gitignore` 常规文件完整快照（含字节内容、节点身份、权限、扩展属性/资源分支与文件级 ACL，P0-R4-02 / P1-R6-06 / P1-R6-07）
struct PinnedGitignoreSnapshot {
    bytes: Vec<u8>,
    identity: Option<FileIdentity>,
    perms: Option<fs::Permissions>,
    xattrs: Vec<(Vec<u8>, Vec<u8>)>,
    acl: Option<Vec<u8>>,
}

/// 通过钉住目录句柄读取 `.gitignore` 常规文件快照（字节内容、节点身份、硬链接数、权限、扩展属性/资源分支及 macOS 文件级 ACL，P0-R4-02 / P1-R6-06 / P1-R6-07）：
/// - 权限元数据、xattr/资源分支、ACL 读取失败一律向上传播并拒绝替换，绝不静默降级为默认权限或丢失访问控制。
fn read_pinned_gitignore_snapshot(
    pinned_root: &PinnedDirectoryHandle,
) -> Result<PinnedGitignoreSnapshot, AppError> {
    match pinned_root
        .open_child_regular_file_nofollow(".gitignore", false)
        .map_err(|err| {
            AppError::invalid_input(format!(
                "仓库根目录下的 .gitignore 为符号链接、重解析点或非常规文件，出于安全保护已拒绝写入: {err}"
            ))
        })? {
        Some((info, mut file)) => {
            if info.nlink > 1 {
                return Err(AppError::invalid_input(
                    "仓库根目录下的 .gitignore 存在多重硬链接，出于安全保护已拒绝写入",
                ));
            }
            // P1-R6-07：权限读取失败一律 fail-closed 向上传播，绝不静默忽略以免把 0600 降级为 0644 发布
            let perms = file
                .metadata()
                .map_err(|err| {
                    AppError::io_error(format!(
                        "读取仓库根 .gitignore 权限元数据失败（为防止降级权限发布已拒绝替换）: {err}"
                    ))
                })?
                .permissions();
            let xattrs = platform::read_file_xattrs(&file).map_err(|err| {
                AppError::io_error(format!(
                    "读取仓库根 .gitignore 扩展属性或资源分支失败（为防止丢失附属内容已拒绝替换）: {err}"
                ))
            })?;
            // P1-R6-06：读取 macOS 文件级 ACL，读取失败一律拒绝替换
            let acl = platform::read_file_acl(&file).map_err(|err| {
                AppError::io_error(format!(
                    "读取仓库根 .gitignore 文件级 ACL 失败（为防止丢失访问控制约束已拒绝替换）: {err}"
                ))
            })?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)
                .map_err(|err| AppError::io_error(format!("读取仓库根 .gitignore 失败: {err}")))?;
            Ok(PinnedGitignoreSnapshot {
                bytes,
                identity: Some(info.identity),
                perms: Some(perms),
                xattrs,
                acl,
            })
        }
        None => Ok(PinnedGitignoreSnapshot {
            bytes: Vec::new(),
            identity: None,
            perms: None,
            xattrs: Vec::new(),
            acl: None,
        }),
    }
}

/// 目录及其常规成员的底层节点身份扫描结果
type DirectoryIdentityScan = (Vec<FileIdentity>, Vec<(Vec<u8>, FileIdentity)>);

/// 递归收集目录自身、全部常规子目录以及目录内常规文件/符号链接成员的底层节点身份（供 P1-N03 / P1-R4-05 物理节点碰撞校验）
fn collect_directory_identities_nofollow(
    dir_path: &Path,
    dir_raw_bytes: &[u8],
) -> Result<DirectoryIdentityScan, AppError> {
    let root_id = platform::symlink_file_identity(dir_path).map_err(|err| {
        AppError::io_error(format!(
            "读取目录 '{}' 底层节点身份失败: {err}",
            dir_path.display()
        ))
    })?;
    let mut dir_ids = vec![root_id];
    let mut member_ids: Vec<(Vec<u8>, FileIdentity)> = Vec::new();
    let mut stack: Vec<(PathBuf, Vec<u8>)> = vec![(dir_path.to_path_buf(), dir_raw_bytes.to_vec())];
    while let Some((cur, cur_raw)) = stack.pop() {
        let entries = fs::read_dir(&cur).map_err(|err| {
            AppError::io_error(format!(
                "遍历目录 '{}' 检查已跟踪目录碰撞失败: {err}",
                cur.display()
            ))
        })?;
        for entry_res in entries {
            let entry = entry_res.map_err(|err| {
                AppError::io_error(format!(
                    "读取目录 '{}' 条目失败: {err}",
                    cur.display()
                ))
            })?;
            let child_name = entry.file_name();
            let child_bytes = child_name.as_encoded_bytes();
            let mut child_raw = Vec::with_capacity(cur_raw.len() + 1 + child_bytes.len());
            child_raw.extend_from_slice(&cur_raw);
            child_raw.push(b'/');
            child_raw.extend_from_slice(child_bytes);

            let child_path = entry.path();
            // P1-R5-04：目录成员身份查询遇到任何权限或 I/O 错误均 fail-closed 报错，绝不静默跳过以免漏掉指向已跟踪文件的硬链接
            let meta = fs::symlink_metadata(&child_path).map_err(|err| {
                AppError::io_error(format!(
                    "读取目录成员 '{}' 元数据失败（无法排除已跟踪文件节点碰撞，已拒绝操作）: {err}",
                    child_path.display()
                ))
            })?;
            let is_reparse = platform::is_symlink_or_reparse_point(&child_path).map_err(|err| {
                AppError::io_error(format!(
                    "检查目录成员 '{}' 符号链接/重解析点属性失败（已拒绝操作）: {err}",
                    child_path.display()
                ))
            })?;
            let child_id = platform::symlink_file_identity(&child_path).map_err(|err| {
                AppError::io_error(format!(
                    "读取目录成员 '{}' 底层节点身份失败（无法排除已跟踪文件硬链接碰撞，已拒绝操作）: {err}",
                    child_path.display()
                ))
            })?;
            if !meta.file_type().is_symlink() && !is_reparse && meta.file_type().is_dir() {
                dir_ids.push(child_id);
                stack.push((child_path, child_raw));
            } else {
                member_ids.push((child_raw, child_id));
            }
        }
    }
    Ok((dir_ids, member_ids))
}

/// 严格按 dir-fd 相对操作与原子 CAS 语义安全追加 `.gitignore`（P0-06 / P0-N03 / P1-07 / P1-09 / P2-N02）：
/// - 临时文件创建、权限设置、刷盘、内容校验、原子替换与失败清理全程持续持有 `tmp_file` 句柄并锚定在 `pinned_root`；
/// - 原 `.gitignore` 不存在时使用不覆盖已存在目标的原子创建（`RENAME_EXCL` / `RENAME_NOREPLACE` / `MoveFileExW(0)`），绝不覆盖并发新建的 `.gitignore`；
/// - 原 `.gitignore` 存在时使用原子交换并核对被换出旧文件字节与身份，若二读后并发修改则自动换回原文件并拒绝；
/// - 发布紧邻前验证临时文件实际字节精确等于 `next_bytes` 且 `nlink == 1`、身份不变，拦截同 inode 原地篡改；
/// - 在二次读取 `.gitignore` 之后、原子提交紧邻前再次复核取消信号与会话状态。
#[allow(clippy::too_many_arguments)]
fn safe_append_gitignore_file_sync(
    canonical_worktree_root: &Path,
    rule: &str,
    operation_id: &str,
    cancel: Option<&CancellationToken>,
    session_closed: &AtomicBool,
    mut hooks: GitignoreTestHooks,
) -> Result<bool, AppError> {
    let pinned_root = platform::open_pinned_directory_nofollow(canonical_worktree_root)
        .map_err(|err| AppError::io_error(format!("钉住仓库根目录句柄失败: {err}")))?;

    let initial_snap = read_pinned_gitignore_snapshot(&pinned_root)?;
    let initial_bytes = initial_snap.bytes;
    let initial_identity = initial_snap.identity;
    let initial_perms = initial_snap.perms;
    let initial_xattrs = initial_snap.xattrs;
    let initial_acl = initial_snap.acl;

    let (next_bytes, already_present) = append_rule_to_gitignore_bytes(&initial_bytes, rule);
    if already_present {
        return Ok(true);
    }

    // P1-R6-08：同目录独占临时文件创建瞬间即为 0600 私有权限，绝不经默认 0666/umask 暴露受限内容
    let mut created_tmp = None;
    for _ in 0..8 {
        let cand = format!(".turret-gitignore-{}.tmp", uuid::Uuid::new_v4().simple());
        match pinned_root.create_child_file_exclusive_nofollow(&cand) {
            Ok((info, file)) => {
                created_tmp = Some((cand, info, file));
                break;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "在已钉住仓库根创建 .gitignore 临时文件失败: {err}"
                )));
            }
        }
    }
    let Some((tmp_name, tmp_info, tmp_file)) = created_tmp else {
        return Err(AppError::io_error(
            "无法在已钉住仓库根分配独占 .gitignore 临时文件名",
        ));
    };
    let mut tmp_guard = PinnedTempFileCleanupGuard::new(
        &pinned_root,
        tmp_name.clone(),
        tmp_info.identity,
        tmp_file,
    );

    tmp_guard
        .file_mut()
        .write_all(&next_bytes)
        .map_err(|err| AppError::io_error(format!("写入 .gitignore 临时内容失败: {err}")))?;

    // P0-R4-02：先复制并读回核验原 `.gitignore` 的全部扩展属性与资源分支，再恢复权限，最后复制并核验文件级 ACL
    if !initial_xattrs.is_empty() {
        platform::apply_and_verify_file_xattrs(tmp_guard.file_mut(), &initial_xattrs).map_err(
            |err| {
                AppError::io_error(format!(
                    "保留原 .gitignore 扩展属性或资源分支失败（已拒绝替换并保留原文件）: {err}"
                ))
            },
        )?;
    }
    // P1-07 / P1-R6-07：直接通过已打开临时文件句柄设置原权限，绝不按路径 chmod 且绝不丢失原文件权限
    if let Some(ref perms) = initial_perms {
        tmp_guard
            .file_mut()
            .set_permissions(perms.clone())
            .map_err(|err| AppError::io_error(format!("设置 .gitignore 临时文件权限失败: {err}")))?;
    }
    // P1-R6-06 / P1-R7-04：若原 `.gitignore` 已存在，精确同步其文件级 ACL 状态（包括原文件为 `None` 无 ACL 时显式清除从父目录继承的额外 ACL，绝不扩大读取权限）；
    // 新建场景已在独占创建时清除继承 ACL 保持私有，此处无需额外扩大。
    if initial_identity.is_some() {
        platform::apply_and_verify_file_acl(tmp_guard.file_mut(), initial_acl.as_deref()).map_err(
            |err| {
                AppError::io_error(format!(
                    "精确同步原 .gitignore 文件级 ACL 失败（已拒绝替换并保留原文件）: {err}"
                ))
            },
        )?;
    }
    tmp_guard
        .file_mut()
        .sync_all()
        .map_err(|err| AppError::io_error(format!("刷盘 .gitignore 临时文件失败: {err}")))?;

    if let Some(hook) = hooks.before_reread.take() {
        hook();
    }

    // 第一次取消复核（二读前）
    check_cancelled(cancel, operation_id, "追加 .gitignore 规则在二次复核前已取消")?;
    if session_closed.load(Ordering::Acquire) {
        return Err(AppError::stale_state(
            "仓库会话在 .gitignore 最终写入前已关闭，已中止写入",
            Some(operation_id.to_string()),
            None,
            None,
        ));
    }

    // 核验仓库根目录句柄自身路径未漂移
    let live_root_reparse =
        platform::is_symlink_or_reparse_point(canonical_worktree_root).map_err(|err| {
            AppError::io_error(format!("写前复核仓库根目录属性失败: {err}"))
        })?;
    let live_root_id = platform::symlink_file_identity(canonical_worktree_root)
        .map_err(|err| AppError::io_error(format!("写前复核仓库根目录身份失败: {err}")))?;
    if live_root_reparse || live_root_id != pinned_root.identity() {
        return Err(AppError::stale_state(
            "仓库根目录在写入 .gitignore 期间发生漂移或替换，已中止写入",
            Some(operation_id.to_string()),
            None,
            None,
        ));
    }

    // 二次读取 `.gitignore` 提前发现并发编辑、并发新建、权限变化、扩展属性或 ACL 变化（P1-R6-06 / P1-R6-07）
    let live_snap = read_pinned_gitignore_snapshot(&pinned_root)?;
    match (initial_identity, live_snap.identity) {
        (None, None) => {}
        (Some(exp_id), Some(act_id))
            if exp_id == act_id
                && live_snap.bytes == initial_bytes
                && live_snap.perms == initial_perms
                && live_snap.xattrs == initial_xattrs
                && live_snap.acl == initial_acl => {}
        _ => {
            return Err(AppError::stale_state(
                "仓库根目录下的 .gitignore 在写入期间被外部并发修改（检测到内容、权限、ACL、附属属性或节点变化），为避免覆盖并发编辑已中止写入，请刷新后重试",
                Some(operation_id.to_string()),
                None,
                None,
            ));
        }
    }

    // P0-R4-02 / P1-R6-06：移交原子替换前再次核验临时文件上的扩展属性、资源分支与文件级 ACL 依然完整一致
    if !initial_xattrs.is_empty() {
        let tmp_xattrs = platform::read_file_xattrs(tmp_guard.file_mut()).map_err(|err| {
            AppError::io_error(format!(
                "发布前复核临时 .gitignore 扩展属性或资源分支失败（已拒绝替换并保留原文件）: {err}"
            ))
        })?;
        for (exp_name, exp_val) in &initial_xattrs {
            let ok = tmp_xattrs
                .iter()
                .any(|(act_name, act_val)| act_name == exp_name && act_val == exp_val);
            if !ok {
                return Err(AppError::io_error(format!(
                    "临时 .gitignore 缺失应保留的扩展属性/资源分支 '{}'，已拒绝替换并保留原文件",
                    String::from_utf8_lossy(exp_name)
                )));
            }
        }
    }
    if initial_identity.is_some() {
        let tmp_acl = platform::read_file_acl(tmp_guard.file_mut()).map_err(|err| {
            AppError::io_error(format!(
                "发布前复核临时 .gitignore 文件级 ACL 失败（已拒绝替换并保留原文件）: {err}"
            ))
        })?;
        if tmp_acl != initial_acl {
            return Err(AppError::io_error(
                "临时 .gitignore 文件级 ACL 与原文件不一致（可能残留额外继承授权），已拒绝替换并保留原文件",
            ));
        }
    }

    // P1-09：在最后一次重新读取 .gitignore 之后、进入原子替换之前再次检查取消与会话关闭
    check_cancelled(cancel, operation_id, "追加 .gitignore 规则在最终替换前已取消")?;
    if session_closed.load(Ordering::Acquire) {
        return Err(AppError::stale_state(
            "仓库会话在 .gitignore 最终替换前已关闭，已中止写入",
            Some(operation_id.to_string()),
            None,
            None,
        ));
    }

    // P0-06 / P0-N03 / P1-07 / P1-09：将持有的 tmp_file 移交平台 CAS 原语执行同 inode 校验 + 原子创建/交换 + 冲突自动回滚
    let owned_tmp_file = tmp_guard.take_for_commit();
    let expected_old = initial_identity.map(|id| (id, initial_bytes.as_slice()));
    let after_reread_hook = hooks.after_reread_before_commit.take();

    pinned_root
        .commit_verified_temp_child_cas_with_barrier(
            &tmp_name,
            tmp_info.identity,
            owned_tmp_file,
            &next_bytes,
            ".gitignore",
            expected_old,
            move || {
                if let Some(hook) = after_reread_hook {
                    hook();
                }
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    return Err(std::io::Error::new(
                        ErrorKind::Interrupted,
                        "追加 .gitignore 规则在原子替换提交瞬间已取消",
                    ));
                }
                if session_closed.load(Ordering::Acquire) {
                    return Err(std::io::Error::new(
                        ErrorKind::Interrupted,
                        "仓库会话在原子替换提交瞬间已关闭",
                    ));
                }
                Ok(())
            },
        )
        .map_err(|err| match err.kind() {
            ErrorKind::Interrupted => {
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    AppError::cancelled(
                        Some(operation_id.to_string()),
                        "追加 .gitignore 规则在原子替换前已取消",
                        None,
                        None,
                    )
                } else {
                    AppError::stale_state(
                        format!("仓库会话在原子替换 .gitignore 前已关闭: {err}"),
                        Some(operation_id.to_string()),
                        None,
                        None,
                    )
                }
            }
            ErrorKind::AlreadyExists => {
                let msg = err.to_string();
                if msg.contains("ROLLBACK_FAILED")
                    || msg.contains("REPLACE_PARTIAL_FAILURE")
                    || msg.contains("SWAP_CONCURRENT_TARGET_CHANGED")
                    || msg.contains("SWAP_VERIFY_IO_ERROR")
                {
                    // P1-R3-04：回滚失败、部分替换或验证 I/O 错误必须如实上报并保留双方恢复路径，绝不声称已恢复原文件
                    AppError::io_error(format!(
                        "更新仓库根 .gitignore 发生并发冲突或部分替换异常，已保留文件与恢复路径供人工核对: {msg}"
                    ))
                } else {
                    AppError::stale_state(
                        format!(
                            "仓库根目录下的 .gitignore 在原子替换窗口内被外部并发创建或修改，已保留外部内容并中止写入，请刷新后重试: {msg}"
                        ),
                        Some(operation_id.to_string()),
                        None,
                        None,
                    )
                }
            }
            ErrorKind::InvalidData => AppError::io_error(format!(
                "检测到 .gitignore 临时文件在刷盘后被外部替换或原地改写，已拒绝发布并清理: {err}"
            )),
            _ => AppError::io_error(format!(
                "基于钉住目录原子更新仓库根 .gitignore 失败（未删除原文件，若有恢复路径请见详情）: {err}"
            )),
        })?;

    Ok(false)
}

/// 在单仓串行写队列内向仓库根目录 `.gitignore` 安全追加忽略规则
pub async fn append_gitignore(
    handle: &RepoHandle,
    request: AppendGitignoreRequest,
    cancel: Option<&CancellationToken>,
) -> Result<AppendGitignoreResponse, AppError> {
    let session_token = handle.session_token();
    append_gitignore_for_session(handle, &session_token, request, cancel).await
}

/// 在已捕获的不可变仓库会话令牌约束下向仓库根 `.gitignore` 追加忽略规则（P1-09）
pub async fn append_gitignore_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: AppendGitignoreRequest,
    cancel: Option<&CancellationToken>,
) -> Result<AppendGitignoreResponse, AppError> {
    append_gitignore_internal(
        handle,
        session_token,
        request,
        cancel,
        GitignoreTestHooks::default(),
    )
    .await
}

#[cfg(test)]
pub(super) async fn append_gitignore_with_before_replace_hook(
    handle: &RepoHandle,
    request: AppendGitignoreRequest,
    cancel: Option<&CancellationToken>,
    before_replace_hook: Option<GitignoreBeforeReplaceHook>,
) -> Result<AppendGitignoreResponse, AppError> {
    let session_token = handle.session_token();
    append_gitignore_internal(
        handle,
        &session_token,
        request,
        cancel,
        GitignoreTestHooks {
            before_reread: before_replace_hook,
            after_reread_before_commit: None,
        },
    )
    .await
}

#[cfg(test)]
pub(super) async fn append_gitignore_with_hooks(
    handle: &RepoHandle,
    request: AppendGitignoreRequest,
    cancel: Option<&CancellationToken>,
    hooks: GitignoreTestHooks,
) -> Result<AppendGitignoreResponse, AppError> {
    let session_token = handle.session_token();
    append_gitignore_internal(handle, &session_token, request, cancel, hooks).await
}

async fn append_gitignore_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: AppendGitignoreRequest,
    cancel: Option<&CancellationToken>,
    hooks: GitignoreTestHooks,
) -> Result<AppendGitignoreResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_append_gitignore_request(&request)?;

    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{}'（代次 {}）已关闭，已拒绝追加 .gitignore 规则",
                request.repo_id,
                session_token.session_generation()
            ),
            Some(request.operation_id),
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let wt_for_val = handle.worktree_root().to_path_buf();
    let path_for_val = request.repo_path.clone();
    let validated =
        tokio::task::spawn_blocking(move || validate_single_write_path(&wt_for_val, &path_for_val))
            .await
            .map_err(|err| {
                AppError::internal_error(format!("校验 Ignore 目标路径任务失败: {err}"))
            })??;

    let normalized_utf8 = std::str::from_utf8(&validated.raw_bytes)
        .map_err(|_| {
            AppError::invalid_input("非 UTF-8 原始字节路径暂不支持自动生成 .gitignore 文本规则")
        })?
        .to_string();

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );
    let extra_envs = handle.git_env_overrides();
    let mode = request.mode;
    let expected_is_directory = request.expected_is_directory;
    let expected_rule = request.expected_rule;
    let handle_for_closure = handle;
    let session_closed_flag = session_token.closed_flag();

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "追加 .gitignore 规则已取消",
                )?;
                if session_token.is_closed()
                    || !handle_for_closure.is_session_token_current(session_token)
                {
                    return Err(AppError::stale_state(
                        "仓库会话已关闭，已中止追加 .gitignore 规则",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                // 1. P1-08 / P1-N03：在队列内严格钉住祖先并探测目标实时存在性、目录类型与底层物理节点身份；
                //    目标消失时绝不按普通文件处理，严防目录规则扩大为父目录
                let wt_probe = ctx.worktree_root.clone();
                let rel_probe = validated.rel_path.clone();
                let raw_probe = validated.raw_bytes.clone();
                let display_probe = normalized_utf8.clone();
                let op_id_probe = ctx.operation_id.clone();
                let base_sv = ctx.base_state_version;
                let base_iv = ctx.base_index_version;
                type GitignoreProbeTuple = (
                    bool,
                    FileIdentity,
                    Vec<FileIdentity>,
                    Vec<(Vec<u8>, FileIdentity)>,
                );
                let (
                    is_directory,
                    target_identity,
                    target_dir_identities,
                    target_member_identities,
                ) = tokio::task::spawn_blocking(move || -> Result<GitignoreProbeTuple, AppError> {
                            let ancestors = PinnedWorktreeAncestorChain::bind(
                                &wt_probe,
                                &rel_probe,
                                &display_probe,
                                false,
                            )
                            .map_err(|err| {
                                if err.message.contains("父目录不存在") {
                                    AppError::stale_state(
                                        format!(
                                            "目标路径 '{display_probe}' 或其父目录在执行前已不存在，已拒绝追加 .gitignore 规则以防扩大匹配范围，请刷新后重试"
                                        ),
                                        Some(op_id_probe.clone()),
                                        Some(base_sv),
                                        Some(base_iv),
                                    )
                                } else {
                                    err
                                }
                            })?;
                            ancestors.verify_unchanged(&wt_probe, &display_probe)?;

                            let full = wt_probe.join(&rel_probe);
                            let meta = match fs::symlink_metadata(&full) {
                                Ok(m) => m,
                                Err(err) if err.kind() == ErrorKind::NotFound => {
                                    return Err(AppError::stale_state(
                                        format!(
                                            "目标路径 '{display_probe}' 在执行前已不存在，已拒绝追加 .gitignore 规则以防目录规则范围扩大，请刷新后重试"
                                        ),
                                        Some(op_id_probe),
                                        Some(base_sv),
                                        Some(base_iv),
                                    ));
                                }
                                Err(err) => {
                                    return Err(AppError::io_error(format!(
                                        "检查目标路径 '{display_probe}' 元数据失败: {err}"
                                    )));
                                }
                            };
                            let is_reparse =
                                platform::is_symlink_or_reparse_point(&full).map_err(|err| {
                                    AppError::io_error(format!(
                                        "检查目标路径 '{display_probe}' 符号链接属性失败: {err}"
                                    ))
                                })?;
                            let target_id =
                                platform::symlink_file_identity(&full).map_err(|err| {
                                    AppError::io_error(format!(
                                        "读取目标路径 '{display_probe}' 物理节点身份失败: {err}"
                                    ))
                                })?;

                            if meta.file_type().is_symlink() || is_reparse {
                                ensure_symlink_stays_within_worktree(
                                    &wt_probe,
                                    &full,
                                    &display_probe,
                                )?;
                                Ok((false, target_id, Vec::new(), Vec::new()))
                            } else if meta.file_type().is_dir() {
                                let (dir_ids, member_ids) =
                                    collect_directory_identities_nofollow(&full, &raw_probe)?;
                                Ok((true, target_id, dir_ids, member_ids))
                            } else if meta.file_type().is_file() {
                                Ok((false, target_id, Vec::new(), Vec::new()))
                            } else {
                                Err(AppError::invalid_input(format!(
                                    "目标路径 '{display_probe}' 为特殊非常规文件，不支持追加 .gitignore 规则"
                                )))
                            }
                        },
                    )
                    .await
                    .map_err(|err| {
                        AppError::internal_error(format!("检查目标目录状态任务失败: {err}"))
                    })??;

                // P1-08：必填预期目录类型强制比对，防止目录变为普通文件后规则范围扩大为父目录
                if is_directory != expected_is_directory {
                    return Err(AppError::stale_state(
                        format!(
                            "目标路径 '{normalized_utf8}' 的文件/目录类型在确认后发生变化（预期目录={expected_is_directory}，当前目录={is_directory}），已拒绝追加 .gitignore 规则"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }

                // 2. P1-N03：在写队列内复用 Discard 同源权威视图，同时保护精确已跟踪、ITA、冲突、大小写别名与底层物理节点碰撞
                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let view = read_discard_authoritative_view(&runner, &ctx, &extra_envs).await?;
                let case_sensitive = platform::is_dir_case_sensitive(&ctx.worktree_root);
                reject_tracked_path_case_alias_or_physical_collision(
                    &ctx.worktree_root,
                    &validated.raw_bytes,
                    is_directory,
                    Some(target_identity),
                    &target_dir_identities,
                    &target_member_identities,
                    &view,
                    case_sensitive,
                    &normalized_utf8,
                    "追加 .gitignore 规则（已跟踪路径直接追加不会停止追踪，请先移除追踪后再忽略）",
                )?;

                // 3. P1-08：构造规范化并完成特殊字符转义的 `.gitignore` 规则，并与必填确认预期规则严格比对
                let rule = build_gitignore_rule(&normalized_utf8, mode, is_directory)?;
                if rule != expected_rule {
                    return Err(AppError::stale_state(
                        format!(
                            "实时生成的 .gitignore 规则（'{rule}'）与确认时的预期规则（'{expected_rule}'）不一致，已拒绝追加"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }

                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "追加 .gitignore 规则已取消",
                )?;
                if session_token.is_closed()
                    || !handle_for_closure.is_session_token_current(session_token)
                {
                    return Err(AppError::stale_state(
                        "仓库会话在写入 .gitignore 前已关闭，已中止操作",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }

                // 4. 安全 dir-fd 无跟随并发复核与原子 CAS 追加至仓库根目录 `.gitignore`
                let wt_write = ctx.worktree_root.clone();
                let rule_write = rule.clone();
                let op_id_write = ctx.operation_id.clone();
                let cancel_write = ctx.cancel.clone();
                let session_closed_write = Arc::clone(&session_closed_flag);
                let already_present = tokio::task::spawn_blocking(move || {
                    safe_append_gitignore_file_sync(
                        &wt_write,
                        &rule_write,
                        &op_id_write,
                        cancel_write.as_ref(),
                        &session_closed_write,
                        hooks,
                    )
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!("写入 .gitignore 任务失败: {err}"))
                })??;

                Ok((rule, already_present))
            },
            |value, snapshot, rescan_err| async move {
                if let Some(err) = rescan_err {
                    return Err(err);
                }
                Ok((value, snapshot))
            },
        )
        .await?;

    let (rule, already_present) = outcome.value;
    Ok(AppendGitignoreResponse {
        snapshot: outcome.snapshot,
        rule,
        already_present,
    })
}
