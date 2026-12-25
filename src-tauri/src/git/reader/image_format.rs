//! 图片格式扩展名与魔数识别。

use super::has_svg_root_element;

/// 支持可视化预览与元数据解析的六种图片格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Svg,
    Webp,
    Gif,
    Ico,
}

impl ImageFormat {
    /// 返回冻结契约中的小写图片格式名称
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Svg => "svg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Ico => "ico",
        }
    }

    /// 返回对应的安全预览 MIME 类型
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Svg => "image/svg+xml",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
            Self::Ico => "image/x-icon",
        }
    }
}

/// 按路径扩展名识别候选图片格式（不区分大小写；仅作候选，必须再与魔数/头部双重校验）
pub fn detect_image_format_by_extension(path: &str) -> Option<ImageFormat> {
    detect_image_format_by_extension_bytes(path.as_bytes())
}

/// 按原始路径字节识别候选图片扩展名（P1-10：完整兼容非 UTF-8 文件名）
pub(super) fn detect_image_format_by_extension_bytes(raw_path: &[u8]) -> Option<ImageFormat> {
    let file_name = raw_path
        .rsplit(|&b| b == b'/' || b == b'\\')
        .next()
        .unwrap_or(raw_path);
    let dot_idx = file_name.iter().rposition(|&b| b == b'.')?;
    if dot_idx == 0 || dot_idx + 1 >= file_name.len() {
        return None;
    }
    let ext = &file_name[dot_idx + 1..];
    if ext.eq_ignore_ascii_case(b"png") {
        Some(ImageFormat::Png)
    } else if ext.eq_ignore_ascii_case(b"jpg") || ext.eq_ignore_ascii_case(b"jpeg") {
        Some(ImageFormat::Jpeg)
    } else if ext.eq_ignore_ascii_case(b"svg") {
        Some(ImageFormat::Svg)
    } else if ext.eq_ignore_ascii_case(b"webp") {
        Some(ImageFormat::Webp)
    } else if ext.eq_ignore_ascii_case(b"gif") {
        Some(ImageFormat::Gif)
    } else if ext.eq_ignore_ascii_case(b"ico") {
        Some(ImageFormat::Ico)
    } else {
        None
    }
}

/// 校验字节前缀是否具备指定图片格式的真实魔数或 SVG 根元素特征
pub fn has_image_magic(bytes: &[u8], expected: ImageFormat) -> bool {
    match expected {
        ImageFormat::Png => {
            bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
        }
        ImageFormat::Jpeg => {
            bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF
        }
        ImageFormat::Gif => {
            bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a")
        }
        ImageFormat::Webp => {
            bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
        }
        ImageFormat::Ico => bytes.len() >= 6 && bytes[..4] == [0x00, 0x00, 0x01, 0x00],
        ImageFormat::Svg => has_svg_root_element(bytes),
    }
}

/// 判断给定两侧 Git 模式是否包含非普通文件类型（如符号链接 `120000` 或子模块 `160000`）
pub(super) fn is_non_regular_mode_pair(old_mode: Option<&str>, new_mode: Option<&str>) -> bool {
    let is_special = |mode: &str| matches!(mode.trim(), "120000" | "160000");
    old_mode.is_some_and(is_special) || new_mode.is_some_and(is_special)
}
