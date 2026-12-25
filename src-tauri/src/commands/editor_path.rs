//! 外部编辑器目标路径编解码校验与工作区安全边界解析：
//! - 严格对接全仓 `gitraw:` / `gitraw:lit:` 原始字节路径编码契约，绝不裁剪普通路径首尾空白；
//! - 仅按 `/` 拦截空段，跨平台拦截 `/` 与 `\` 下的 `.`、`..` 与 `.git` 变体，保留 POSIX 字面反斜杠冲突文件名；
//! - 前置逐段 `symlink_metadata` 阻断父目录符号链接穿越，对规范化目标路径复核仓内任意层级 `.git`、主仓/linked worktree 的 `git_dir`/`common_dir` 与子模块 `.git`；
//! - `worktree_root` 拒绝符号链接替换，`git_dir`/`common_dir` 规范化失败严格 fail-closed。

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::git::reader::decode_repo_path_bytes;
use crate::ipc::AppError;
use crate::platform;

/// 构造可重试的本地 I/O 类错误（自动经过诊断脱敏边界）
pub(super) fn retryable_io_error(message: impl Into<String>) -> AppError {
    let mut err = AppError::io_error(message);
    err.retryable = true;
    err
}

/// 判断字符是否属于 HFS+/APFS 文件系统路径比较时默认忽略的不可见 Unicode 码点（防御 `.git` 隐形字符绕过）
fn is_hfs_ignorable_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{200C}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{206A}'..='\u{206F}' | '\u{FEFF}'
    )
}

/// 判断单个路径段字节序列是否命中 `.git` 元数据目录/指针名（含大小写变体、尾部点/空白、NTFS ADS 流、HFS+ 隐形字符与 Windows 8.3 短名 `GIT~1`）
pub(super) fn is_dot_git_segment_bytes(seg: &[u8]) -> bool {
    let trimmed_bytes = {
        let mut end = seg.len();
        while end > 0 && matches!(seg[end - 1], b'.' | b' ') {
            end -= 1;
        }
        &seg[..end]
    };

    if is_dot_git_ascii_token(trimmed_bytes) {
        return true;
    }

    if let Ok(utf8) = std::str::from_utf8(seg) {
        let filtered: String = utf8
            .chars()
            .filter(|&ch| !is_hfs_ignorable_char(ch))
            .collect();
        let cleaned = filtered.trim_end_matches(['.', ' ']);
        if is_dot_git_ascii_token(cleaned.as_bytes()) {
            return true;
        }
        // 防御 Windows NTFS 备用数据流（如 `.git::$DATA` / `GIT~1:foo`）
        if let Some((before_colon, _)) = cleaned.split_once(':') {
            let stream_base = before_colon.trim_end_matches(['.', ' ']);
            if is_dot_git_ascii_token(stream_base.as_bytes()) {
                return true;
            }
        }
    } else if let Some(colon_idx) = trimmed_bytes.iter().position(|&b| b == b':') {
        let mut base = &trimmed_bytes[..colon_idx];
        while !base.is_empty() && matches!(base[base.len() - 1], b'.' | b' ') {
            base = &base[..base.len() - 1];
        }
        if is_dot_git_ascii_token(base) {
            return true;
        }
    }

    false
}

/// 判断已清洗的 ASCII 字节片段是否为 `.git` 或 Windows NTFS 8.3 短名 `GIT~<digits>`
fn is_dot_git_ascii_token(token: &[u8]) -> bool {
    if token.eq_ignore_ascii_case(b".git") {
        return true;
    }
    if token.len() >= 5 && token[..4].eq_ignore_ascii_case(b"git~") {
        let suffix = &token[4..];
        if !suffix.is_empty() && suffix.iter().all(u8::is_ascii_digit) {
            return true;
        }
    }
    false
}

/// 解码并严格校验外部编辑器请求中的仓库工作区相对路径：
/// - 严禁对 `raw_path` 做 `.trim()`，以保留带首尾空白的合法文件名；
/// - 完整支持全仓统一的 `gitraw:`（含纯空格文件如 `gitraw:20` 及非 UTF-8 原始字节）与 `gitraw:lit:` 编码契约；
/// - 仅按 `/` 拒绝空路径段，跨平台按 `/` 与 `\` 拒绝 `.`、`..` 与 `.git` 变体，避免在 POSIX 下误杀合法含反斜杠冲突文件名。
pub fn validate_open_in_editor_request_path(raw_path: &str) -> Result<PathBuf, AppError> {
    if raw_path.is_empty() {
        return Err(AppError::invalid_input(
            "文件路径不能为空，无法用外部编辑器打开",
        ));
    }
    if raw_path.contains('\0')
        || raw_path
            .chars()
            .any(|ch| ch.is_ascii_control() || ch.is_control())
    {
        return Err(AppError::invalid_input(
            "文件路径包含 NUL 或控制字符，已拒绝用外部编辑器打开",
        ));
    }

    let raw_bytes = decode_repo_path_bytes(raw_path).map_err(|_| {
        AppError::invalid_input("文件路径编码格式无效（gitraw 编码损坏），无法用外部编辑器打开")
    })?;
    if raw_bytes.is_empty() {
        return Err(AppError::invalid_input(
            "解码后的文件路径不能为空，无法用外部编辑器打开",
        ));
    }
    if raw_bytes.contains(&0) {
        return Err(AppError::invalid_input(
            "文件路径包含 NUL 字节，已拒绝用外部编辑器打开",
        ));
    }
    if raw_bytes.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return Err(AppError::invalid_input(
            "文件路径包含 ASCII 控制字符，已拒绝用外部编辑器打开",
        ));
    }
    if let Ok(decoded_utf8) = std::str::from_utf8(&raw_bytes) {
        if decoded_utf8.chars().any(char::is_control) {
            return Err(AppError::invalid_input(
                "文件路径包含非法控制字符，已拒绝用外部编辑器打开",
            ));
        }
    }

    if raw_bytes[0] == b'/' || raw_bytes[0] == b'\\' {
        return Err(AppError::invalid_input(
            "文件路径必须为仓库工作区相对路径，禁止使用绝对路径或 UNC 路径",
        ));
    }
    if raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return Err(AppError::invalid_input(
            "文件路径禁止包含 Windows 盘符前缀，必须为仓库工作区相对路径",
        ));
    }

    // 仅按 POSIX 分隔符 `/` 拦截空路径段、`.`、`..` 与 `.git` 变体
    for segment in raw_bytes.split(|&b| b == b'/') {
        if segment.is_empty() {
            return Err(AppError::invalid_input(
                "文件路径包含空路径段或非法斜杠分隔，已拒绝用外部编辑器打开",
            ));
        }
        if segment == b"." || segment == b".." {
            return Err(AppError::invalid_input(
                "文件路径禁止包含 '.' 或 '..' 目录穿越段",
            ));
        }
        if is_dot_git_segment_bytes(segment) {
            return Err(AppError::invalid_input(
                "禁止用外部编辑器打开 .git 内部元数据路径",
            ));
        }
    }

    // 跨平台防御 `\` 分隔符形式的 `.` / `..` 穿越与 `.git` 段访问（不拒绝 `\` 产生的空段以保留 POSIX 合法反斜杠文件名）
    for segment in raw_bytes.split(|&b| b == b'/' || b == b'\\') {
        if segment == b"." || segment == b".." {
            return Err(AppError::invalid_input(
                "文件路径禁止包含 '.' 或 '..' 目录穿越段",
            ));
        }
        if is_dot_git_segment_bytes(segment) {
            return Err(AppError::invalid_input(
                "禁止用外部编辑器打开 .git 内部元数据路径",
            ));
        }
    }

    let rel_path = platform::path_buf_from_raw_bytes(&raw_bytes).map_err(|err| {
        AppError::invalid_input(format!(
            "文件路径编码在当前平台不受支持，无法用外部编辑器打开：{err}"
        ))
    })?;
    if rel_path.is_absolute() {
        return Err(AppError::invalid_input(
            "文件路径必须为仓库工作区相对路径，禁止使用绝对路径",
        ));
    }

    let mut normalized = PathBuf::new();
    let mut segment_count = 0usize;
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                if is_dot_git_segment_bytes(seg.as_encoded_bytes()) {
                    return Err(AppError::invalid_input(
                        "禁止用外部编辑器打开 .git 内部元数据路径",
                    ));
                }
                normalized.push(seg);
                segment_count += 1;
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(AppError::invalid_input(
                    "文件路径仅允许包含普通相对路径组件，禁止目录穿越或根前缀",
                ));
            }
        }
    }

    if segment_count == 0 {
        return Err(AppError::invalid_input(
            "文件路径不能为空，无法用外部编辑器打开",
        ));
    }

    Ok(normalized)
}

/// 核验 `worktree_root` 非符号链接并 fail-closed 规范化 `worktree_root` / `git_dir` / `common_dir`
fn canonicalize_repo_boundaries_fail_closed(
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
) -> Result<(PathBuf, PathBuf, PathBuf), AppError> {
    let wt_meta = fs::symlink_metadata(worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "无法读取仓库工作区根目录元数据，已拒绝用外部编辑器打开：{err}"
        ))
    })?;
    if wt_meta.file_type().is_symlink()
        || platform::is_symlink_or_reparse_point(worktree_root).unwrap_or(false)
    {
        return Err(AppError::invalid_input(
            "仓库工作区根目录为符号链接或重解析点，出于安全限制已拒绝用外部编辑器打开",
        ));
    }
    if !wt_meta.is_dir() {
        return Err(AppError::invalid_input(
            "仓库工作区根路径不是有效目录，已拒绝用外部编辑器打开",
        ));
    }

    let canonical_worktree_root = fs::canonicalize(worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "无法解析仓库工作区根目录，无法用外部编辑器打开文件：{err}"
        ))
    })?;

    // fail-closed：git_dir 与 common_dir 必须可成功规范化且为目录，严禁静默放行
    let canonical_git_dir = fs::canonicalize(git_dir).map_err(|err| {
        AppError::io_error(format!(
            "无法验证仓库 Git 元数据目录（git_dir），出于安全限制已拒绝用外部编辑器打开：{err}"
        ))
    })?;
    if !canonical_git_dir.is_dir() {
        return Err(AppError::invalid_input(
            "仓库 Git 元数据目录（git_dir）无效，出于安全限制已拒绝用外部编辑器打开",
        ));
    }

    let canonical_common_dir = fs::canonicalize(common_dir).map_err(|err| {
        AppError::io_error(format!(
            "无法验证仓库 Git 共享元数据目录（common_dir），出于安全限制已拒绝用外部编辑器打开：{err}"
        ))
    })?;
    if !canonical_common_dir.is_dir() {
        return Err(AppError::invalid_input(
            "仓库 Git 共享元数据目录（common_dir）无效，出于安全限制已拒绝用外部编辑器打开",
        ));
    }

    Ok((
        canonical_worktree_root,
        canonical_git_dir,
        canonical_common_dir,
    ))
}

/// 逐段无跟随校验所有父目录组件，彻底阻断一切父目录符号链接/重解析点穿越，并返回叶节点候选路径
fn verify_ancestors_nofollow_and_build_candidate(
    canonical_worktree_root: &Path,
    components: &[&OsStr],
) -> Result<PathBuf, AppError> {
    let mut cursor = canonical_worktree_root.to_path_buf();

    for seg in &components[..components.len().saturating_sub(1)] {
        cursor.push(seg);
        let dir_meta = match fs::symlink_metadata(&cursor) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Err(retryable_io_error(
                    "文件在工作区中不存在，无法用外部编辑器打开",
                ));
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "无法读取目标路径父目录元数据，无法用外部编辑器打开：{err}"
                )));
            }
        };

        if dir_meta.file_type().is_symlink()
            || platform::is_symlink_or_reparse_point(&cursor).unwrap_or(false)
        {
            return Err(AppError::invalid_input(
                "目标路径经过符号链接目录，出于安全限制已拒绝用外部编辑器打开",
            ));
        }
        if !dir_meta.is_dir() {
            return Err(AppError::invalid_input(
                "目标路径的父级路径不是目录，无法用外部编辑器打开",
            ));
        }

        let canon_dir = fs::canonicalize(&cursor).map_err(|err| {
            AppError::io_error(format!(
                "无法解析目标路径父目录规范路径，无法用外部编辑器打开：{err}"
            ))
        })?;
        let rel_dir = canon_dir
            .strip_prefix(canonical_worktree_root)
            .map_err(|_| {
                AppError::invalid_input(
                    "目标路径父目录逃逸仓库工作区之外，出于安全限制已拒绝用外部编辑器打开",
                )
            })?;
        for comp in rel_dir.components() {
            if let Component::Normal(dir_seg) = comp {
                if is_dot_git_segment_bytes(dir_seg.as_encoded_bytes()) {
                    return Err(AppError::invalid_input(
                        "目标路径经过 .git 内部元数据目录，已拒绝用外部编辑器打开",
                    ));
                }
            }
        }
    }

    cursor.push(components[components.len() - 1]);
    Ok(cursor)
}

/// 校验并解析仓库工作区内允许外部编辑器打开的规范化普通文件绝对路径
///
/// 安全约束：
/// - 严禁裁剪 `raw_path` 首尾空白；完整支持 `gitraw:` / `gitraw:lit:` 编码契约与 POSIX 字面反斜杠文件名；
/// - 拒绝空路径、NUL/控制字符、绝对路径、Windows 盘符/UNC、`/` 空段及 `/` 或 `\` 下的 `..`/`.` 穿越与 `.git` 变体；
/// - 拒绝 `worktree_root` 自身为符号链接，对 `git_dir` / `common_dir` 规范化采用 fail-closed；
/// - 前置逐段无跟随检查全部父目录，彻底阻断父目录符号链接穿越；
/// - 对 `canonicalize` 后的真实目标复核仓内归属、`git_dir`/`common_dir` 隔离，以及规范相对路径中任意层级 `.git`（防御 linked worktree `<wt>/.git`、子模块 `.git` 与嵌套仓库绕过）；
/// - 仅允许普通文件（拒绝目录、FIFO、socket 等非普通文件）。
pub fn resolve_safe_editor_target_path(
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    raw_path: &str,
) -> Result<PathBuf, AppError> {
    let rel_path = validate_open_in_editor_request_path(raw_path)?;
    let (canonical_worktree_root, canonical_git_dir, canonical_common_dir) =
        canonicalize_repo_boundaries_fail_closed(worktree_root, git_dir, common_dir)?;

    let components: Vec<&OsStr> = rel_path
        .components()
        .map(|comp| match comp {
            Component::Normal(seg) => Ok(seg),
            _ => Err(AppError::invalid_input(
                "文件路径仅允许包含普通相对路径组件，禁止目录穿越或根前缀",
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if components.is_empty() {
        return Err(AppError::invalid_input(
            "文件路径不能为空，无法用外部编辑器打开",
        ));
    }

    // 1. 前置逐级无跟随检查全部祖先目录，阻断一切父目录符号链接穿越
    let candidate =
        verify_ancestors_nofollow_and_build_candidate(&canonical_worktree_root, &components)?;

    // 2. 检查叶节点自身元数据，精确区分「文件不存在（如冲突删除）」与「坏符号链接」
    let link_meta = match fs::symlink_metadata(&candidate) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(retryable_io_error(
                "文件在工作区中不存在，无法用外部编辑器打开",
            ));
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "无法读取目标文件元数据，无法用外部编辑器打开：{err}"
            )));
        }
    };

    let is_symlink = link_meta.file_type().is_symlink()
        || platform::is_symlink_or_reparse_point(&candidate).unwrap_or(false);

    // 3. 解析真实规范路径
    let canonical_target = match fs::canonicalize(&candidate) {
        Ok(path) => path,
        Err(err) if is_symlink => {
            return Err(AppError::invalid_input(format!(
                "目标路径为失效的符号链接，无法用外部编辑器打开：{err}"
            )));
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(retryable_io_error(
                "文件在工作区中不存在，无法用外部编辑器打开",
            ));
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "无法解析目标文件规范路径，无法用外部编辑器打开：{err}"
            )));
        }
    };

    // 4. 校验规范目标严格落于工作区根内、且不落入 git_dir / common_dir
    if canonical_target.starts_with(&canonical_git_dir) {
        return Err(AppError::invalid_input(
            "目标路径指向 Git 内部元数据目录，已拒绝用外部编辑器打开",
        ));
    }
    if canonical_target.starts_with(&canonical_common_dir) {
        return Err(AppError::invalid_input(
            "目标路径指向 Git 共享元数据目录，已拒绝用外部编辑器打开",
        ));
    }

    let rel_canon = canonical_target
        .strip_prefix(&canonical_worktree_root)
        .map_err(|_| {
            AppError::invalid_input(
                "目标路径指向仓库工作区之外，出于安全限制已拒绝用外部编辑器打开",
            )
        })?;
    if rel_canon.as_os_str().is_empty() {
        return Err(AppError::invalid_input(
            "目标路径指向仓库根目录而非普通文件，无法用外部编辑器打开",
        ));
    }

    // 5. 复核规范相对路径的任意层级组件，彻底阻断经符号链接访问 linked worktree `<wt>/.git`、子模块 `.git` 或嵌套仓 `.git`
    for comp in rel_canon.components() {
        match comp {
            Component::Normal(seg) => {
                if is_dot_git_segment_bytes(seg.as_encoded_bytes()) {
                    return Err(AppError::invalid_input(
                        "目标路径指向 .git 内部元数据路径，已拒绝用外部编辑器打开",
                    ));
                }
            }
            _ => {
                return Err(AppError::invalid_input(
                    "目标规范路径包含非法路径组件，已拒绝用外部编辑器打开",
                ));
            }
        }
    }

    // 6. 校验最终目标必须是普通文件（拒绝目录、FIFO、socket 等）
    let target_meta = fs::metadata(&canonical_target).map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            retryable_io_error("文件在工作区中不存在，无法用外部编辑器打开")
        } else {
            AppError::io_error(format!("无法读取目标文件属性，无法用外部编辑器打开：{err}"))
        }
    })?;

    if target_meta.is_dir() {
        return Err(AppError::invalid_input(
            "目标路径是目录而非普通文件，无法用外部编辑器打开",
        ));
    }
    if !target_meta.is_file() {
        return Err(AppError::invalid_input(
            "目标路径不是普通文件（如管道、套接字或设备文件），已拒绝用外部编辑器打开",
        ));
    }

    Ok(canonical_target)
}
