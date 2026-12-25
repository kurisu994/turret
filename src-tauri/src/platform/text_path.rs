//! 无损文本换行、路径归一化与 Windows 路径辅助

use super::*;

/// 文本行尾风格（含混合行尾标记）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "lowercase"))]
pub enum LineEnding {
    Lf,
    Crlf,
    Mixed,
}

/// 保留逐行行尾与末尾换行标记的无损归一化文本
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct NormalizedText {
    pub content: String,
    pub line_ending: LineEnding,
    pub line_endings: Vec<LineEnding>,
    pub has_trailing_newline: bool,
}

/// 区分 OS 规范路径与界面展示路径的归一化结构
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct NormalizedPath {
    pub git_path: String,
    pub display_path: String,
    pub target: PlatformTarget,
}

/// Git 历史/索引内部原始路径标识（按原始字节可逆编码，绝不将字面 `a\b` 合并为 `a/b`）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct GitRawPath {
    pub raw_bytes_hex: String,
    pub display_lossy: String,
}

impl GitRawPath {
    /// 从原始字节构造可逆 Git 路径标识
    pub fn from_bytes(bytes: &[u8]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut raw_bytes_hex = String::with_capacity(bytes.len() * 2);
        for &byte in bytes {
            raw_bytes_hex.push(HEX[(byte >> 4) as usize] as char);
            raw_bytes_hex.push(HEX[(byte & 0x0f) as usize] as char);
        }
        Self {
            raw_bytes_hex,
            display_lossy: String::from_utf8_lossy(bytes).into_owned(),
        }
    }

    /// 从 UTF-8 Git 路径文本构造可逆路径标识（原样保留字面反斜杠）
    pub fn from_git_str(path: &str) -> Self {
        Self::from_bytes(path.as_bytes())
    }

    /// 无损还原为原始 Git 路径字节序列
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let bytes = self.raw_bytes_hex.as_bytes();
        if !bytes.len().is_multiple_of(2) {
            return Err("Invalid GitRawPath hex length".to_string());
        }
        let mut out = Vec::with_capacity(bytes.len() / 2);
        for pair in bytes.as_chunks::<2>().0 {
            let hi = decode_hex_nibble(pair[0])?;
            let lo = decode_hex_nibble(pair[1])?;
            out.push((hi << 4) | lo);
        }
        Ok(out)
    }
}

pub(super) fn decode_hex_nibble(ch: u8) -> Result<u8, String> {
    match ch {
        b'0'..=b'9' => Ok(ch - b'0'),
        b'a'..=b'f' => Ok(ch - b'a' + 10),
        b'A'..=b'F' => Ok(ch - b'A' + 10),
        _ => Err(format!("Invalid hex character byte: {ch}")),
    }
}
/// 剥离 Windows 扩展长度前缀（`\\?\C:\...` -> `C:\...`，`\\?\UNC\server\share\...` -> `\\server\share\...`），供 `cmd.exe` / `mklink` 等不支持 verbatim 前缀的命令行工具使用
#[allow(dead_code)]
pub(super) fn strip_windows_verbatim_prefix_for_cmd(path: &std::path::Path) -> std::ffi::OsString {
    if let Some(text) = path.to_str() {
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            let rest_bytes = rest.as_bytes();
            if rest_bytes.len() >= 4
                && rest_bytes[0..3].eq_ignore_ascii_case(b"UNC")
                && rest_bytes[3] == b'\\'
            {
                return std::ffi::OsString::from(format!(r"\\{}", &rest[4..]));
            }
            if rest_bytes.len() >= 3
                && rest_bytes[0].is_ascii_alphabetic()
                && rest_bytes[1] == b':'
                && rest_bytes[2] == b'\\'
            {
                return std::ffi::OsString::from(rest);
            }
        }
    }
    path.as_os_str().to_os_string()
}

/// 翻转文件名中首个 ASCII 字母的大小写（用于只读探测目录所在卷的大小写敏感性）
#[allow(dead_code)]
pub(super) fn flip_first_ascii_alpha_case(name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    let text = name.to_str()?;
    let mut flipped = String::with_capacity(text.len());
    let mut changed = false;
    for ch in text.chars() {
        if !changed && ch.is_ascii_alphabetic() {
            let next = if ch.is_ascii_lowercase() {
                ch.to_ascii_uppercase()
            } else {
                ch.to_ascii_lowercase()
            };
            flipped.push(next);
            changed = true;
        } else {
            flipped.push(ch);
        }
    }
    changed.then(|| std::ffi::OsString::from(flipped))
}

/// 通过只读比对目录内已有条目及同卷目录自身的大小写别名节点身份，探测目录所在文件系统的大小写敏感性（零磁盘写入）
#[allow(dead_code)]
pub(super) fn probe_dir_case_sensitivity_readonly(
    dir: &std::path::Path,
    default_case_sensitive: bool,
) -> bool {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.take(64).flatten() {
            let orig_name = entry.file_name();
            let Some(flipped_name) = flip_first_ascii_alpha_case(&orig_name) else {
                continue;
            };
            let orig_path = entry.path();
            let Ok(orig_id) = symlink_file_identity(&orig_path) else {
                continue;
            };
            let flipped_path = dir.join(flipped_name);
            match symlink_file_identity(&flipped_path) {
                Ok(flipped_id) if flipped_id == orig_id => return false,
                Ok(_) => return true,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
                Err(_) => continue,
            }
        }
    }

    if let (Some(leaf_name), Some(parent)) = (dir.file_name(), dir.parent()) {
        if let (Some(flipped_leaf), Ok(dir_id), Ok(parent_id)) = (
            flip_first_ascii_alpha_case(leaf_name),
            symlink_file_identity(dir),
            symlink_file_identity(parent),
        ) {
            if dir_id.volume_id == parent_id.volume_id {
                let sibling_path = parent.join(flipped_leaf);
                match symlink_file_identity(&sibling_path) {
                    Ok(sib_id) if sib_id == dir_id => return false,
                    Ok(_) => return true,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
                    Err(_) => {}
                }
            }
        }
    }

    default_case_sensitive
}

/// 将原始文本归一化为 LF 内容并逐行记录原始行尾（无损支持 LF / CRLF / 混合行尾）
pub fn normalize_text(raw: &str) -> NormalizedText {
    let mut content = String::with_capacity(raw.len());
    let mut line_endings = Vec::new();
    let bytes = raw.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] == b'\r' && idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
            content.push('\n');
            line_endings.push(LineEnding::Crlf);
            idx += 2;
        } else if bytes[idx] == b'\n' {
            content.push('\n');
            line_endings.push(LineEnding::Lf);
            idx += 1;
        } else {
            let ch = raw[idx..].chars().next().expect("valid utf-8 boundary");
            content.push(ch);
            idx += ch.len_utf8();
        }
    }

    let has_crlf = line_endings.contains(&LineEnding::Crlf);
    let has_lf = line_endings.contains(&LineEnding::Lf);
    let line_ending = match (has_crlf, has_lf) {
        (true, true) => LineEnding::Mixed,
        (true, false) => LineEnding::Crlf,
        _ => LineEnding::Lf,
    };
    let has_trailing_newline = raw.ends_with('\n');

    NormalizedText {
        content,
        line_ending,
        line_endings,
        has_trailing_newline,
    }
}

/// 根据 NormalizedText 逐行记录的行尾与末尾换行标志无损还原原始字节形式
pub fn restore_text(norm: &NormalizedText) -> String {
    let mut content = norm.content.clone();
    if norm.has_trailing_newline && !content.ends_with('\n') {
        content.push('\n');
    } else if !norm.has_trailing_newline && content.ends_with('\n') {
        content.pop();
    }

    let fallback_ending = match norm.line_ending {
        LineEnding::Crlf => LineEnding::Crlf,
        LineEnding::Lf | LineEnding::Mixed => LineEnding::Lf,
    };

    let mut restored = String::with_capacity(content.len() + norm.line_endings.len());
    let mut newline_idx = 0usize;
    for ch in content.chars() {
        if ch == '\n' {
            let ending = norm
                .line_endings
                .get(newline_idx)
                .copied()
                .unwrap_or(fallback_ending);
            newline_idx += 1;
            match ending {
                LineEnding::Crlf => restored.push_str("\r\n"),
                LineEnding::Lf | LineEnding::Mixed => restored.push('\n'),
            }
        } else {
            restored.push(ch);
        }
    }
    restored
}

pub(super) fn collapse_slashes(input: &str, preserve_leading_unc: bool) -> String {
    if preserve_leading_unc && input.starts_with("//?/") {
        let rest = &input[4..];
        let mut out = String::with_capacity(input.len());
        out.push_str("//?/");
        let mut prev_slash = false;
        for ch in rest.chars() {
            if ch == '/' {
                if !prev_slash {
                    out.push('/');
                }
                prev_slash = true;
            } else {
                prev_slash = false;
                out.push(ch);
            }
        }
        return out;
    }

    let is_unc = preserve_leading_unc && input.starts_with("//") && !input.starts_with("///");
    let (prefix, rest) = if is_unc {
        ("//", input.trim_start_matches('/'))
    } else {
        ("", input)
    };
    let mut out = String::with_capacity(input.len());
    out.push_str(prefix);
    let mut prev_slash = false;
    for ch in rest.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            prev_slash = false;
            out.push(ch);
        }
    }
    out
}

pub(super) fn is_windows_extended_drive_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() == 7
        && bytes.starts_with(b"//?/")
        && bytes[4].is_ascii_alphabetic()
        && bytes[5] == b':'
        && bytes[6] == b'/'
}

pub(super) fn is_windows_extended_unc_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.len() < 8 || !bytes[..8].eq_ignore_ascii_case(b"//?/UNC/") {
        return false;
    }
    let rest = &path[8..];
    if rest.is_empty() {
        return true;
    }
    let Some(without_trailing) = rest.strip_suffix('/') else {
        return false;
    };
    let mut segments = without_trailing.split('/');
    matches!(
        (segments.next(), segments.next(), segments.next()),
        (Some(server), Some(share), None) if !server.is_empty() && !share.is_empty()
    )
}

pub(super) fn is_windows_unc_share_root(path: &str) -> bool {
    if !path.starts_with("//") || path.starts_with("///") || path.starts_with("//?/") {
        return false;
    }
    let trimmed = path.trim_end_matches('/');
    let rest = &trimmed[2..];
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    parts.len() == 2 && path.ends_with('/')
}

pub(super) fn trim_trailing_slash(mut path: String, target: PlatformTarget) -> String {
    while path.ends_with('/') {
        if path == "/" {
            break;
        }
        if target == PlatformTarget::Windows {
            if path == "//"
                || is_windows_extended_drive_root(&path)
                || is_windows_extended_unc_root(&path)
                || is_windows_unc_share_root(&path)
            {
                break;
            }
            let bytes = path.as_bytes();
            if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                break;
            }
        }
        path.pop();
    }
    path
}

/// 归一化 OS 文件系统路径与界面展示路径（保留 Windows 盘根、`\\?\C:\` 扩展盘根与 UNC 根，POSIX 保留字面反斜杠）
/// 注：Git 内部历史/索引路径标识请使用 [`GitRawPath`]，禁止对历史对象路径执行反斜杠替换。
pub fn normalize_os_path(raw: &str, target: PlatformTarget) -> NormalizedPath {
    let converted = match target {
        PlatformTarget::Windows => raw.replace('\\', "/"),
        PlatformTarget::MacOs | PlatformTarget::Linux => raw.to_string(),
    };
    let collapsed = collapse_slashes(&converted, target == PlatformTarget::Windows);
    let git_path = trim_trailing_slash(collapsed, target);
    let display_path = format_display_path(&git_path, target);
    NormalizedPath {
        git_path,
        display_path,
        target,
    }
}

/// 兼容别名：归一化操作系统路径（Git 历史对象路径请使用 [`GitRawPath`]）
pub fn normalize_git_path(raw: &str, target: PlatformTarget) -> NormalizedPath {
    normalize_os_path(raw, target)
}

/// 将归一化后的路径格式化为目标平台界面展示路径
pub fn format_display_path(git_path: &str, target: PlatformTarget) -> String {
    match target {
        PlatformTarget::Windows => git_path.replace('/', "\\"),
        PlatformTarget::MacOs | PlatformTarget::Linux => git_path.to_string(),
    }
}
