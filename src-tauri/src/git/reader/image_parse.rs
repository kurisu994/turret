//! PNG/JPEG/WebP 图片头部尺寸解析。

use super::{
    has_image_magic, parse_and_audit_svg, parse_gif_dimensions, parse_ico_dimensions, ImageFormat,
    ParsedImageMetrics,
};

/// 按格式解析纯 Rust 像素宽高、多帧/多图解码像素总预算与可选 SVG 安全拦截原因
pub(super) fn parse_dimensions_for_format(
    bytes: &[u8],
    format: ImageFormat,
    is_prefix_only: bool,
) -> ParsedImageMetrics {
    match format {
        ImageFormat::Png => match parse_png_dimensions(bytes, is_prefix_only) {
            Ok((width, height)) => ParsedImageMetrics::Ok {
                width,
                height,
                total_decode_pixels: u64::from(width).saturating_mul(u64::from(height)),
                unsafe_reason: None,
            },
            Err(err) => ParsedImageMetrics::Corrupted(err),
        },
        ImageFormat::Jpeg => match parse_jpeg_dimensions(bytes, is_prefix_only) {
            Ok((width, height)) => ParsedImageMetrics::Ok {
                width,
                height,
                total_decode_pixels: u64::from(width).saturating_mul(u64::from(height)),
                unsafe_reason: None,
            },
            Err(err) => ParsedImageMetrics::Corrupted(err),
        },
        ImageFormat::Webp => match parse_webp_dimensions(bytes, is_prefix_only) {
            Ok((width, height)) => ParsedImageMetrics::Ok {
                width,
                height,
                total_decode_pixels: u64::from(width).saturating_mul(u64::from(height)),
                unsafe_reason: None,
            },
            Err(err) => ParsedImageMetrics::Corrupted(err),
        },
        ImageFormat::Gif => parse_gif_dimensions(bytes, is_prefix_only),
        ImageFormat::Ico => parse_ico_dimensions(bytes, is_prefix_only),
        ImageFormat::Svg => match parse_and_audit_svg(bytes, is_prefix_only) {
            Ok(inspection) => ParsedImageMetrics::Ok {
                width: inspection.width,
                height: inspection.height,
                total_decode_pixels: u64::from(inspection.width)
                    .saturating_mul(u64::from(inspection.height)),
                unsafe_reason: inspection.unsafe_reason,
            },
            Err(err) => ParsedImageMetrics::Corrupted(err),
        },
    }
}

/// 解析 PNG IHDR 像素尺寸并核验完整 chunk 结构（P0-13：首 chunk 必为 IHDR、至少存在一个有效非空 IDAT 且连续并遍历至 IEND）
pub(super) fn parse_png_dimensions(
    bytes: &[u8],
    is_prefix_only: bool,
) -> Result<(u32, u32), String> {
    if !has_image_magic(bytes, ImageFormat::Png) {
        return Err("missing PNG signature".to_string());
    }
    let min_len = if is_prefix_only { 29 } else { 33 };
    if bytes.len() < min_len {
        return Err("truncated PNG IHDR chunk".to_string());
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 || &bytes[12..16] != b"IHDR" {
        return Err("invalid or missing PNG IHDR chunk".to_string());
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 || width > 0x7FFF_FFFF || height > 0x7FFF_FFFF {
        return Err("PNG dimensions out of valid range".to_string());
    }

    let bit_depth = bytes[24];
    let color_type = bytes[25];
    let compression = bytes[26];
    let filter = bytes[27];
    let interlace = bytes[28];

    let valid_depth = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if !valid_depth || compression != 0 || filter != 0 || interlace > 1 {
        return Err("invalid PNG IHDR metadata fields".to_string());
    }

    if !is_prefix_only {
        let mut pos = 8usize;
        let mut chunks_seen = 0usize;
        let mut saw_iend = false;
        let mut saw_idat = false;
        let mut idat_ended = false;
        let mut has_non_empty_idat = false;
        while pos < bytes.len() && chunks_seen < 65_536 {
            chunks_seen += 1;
            let header_end = pos
                .checked_add(8)
                .ok_or_else(|| "PNG chunk header offset overflow".to_string())?;
            if header_end > bytes.len() {
                return Err("truncated PNG chunk header".to_string());
            }
            let chunk_len = usize::try_from(u32::from_be_bytes([
                bytes[pos],
                bytes[pos + 1],
                bytes[pos + 2],
                bytes[pos + 3],
            ]))
            .map_err(|_| "PNG chunk length exceeds usize".to_string())?;
            let chunk_type = &bytes[pos + 4..pos + 8];
            if !chunk_type.iter().all(u8::is_ascii_alphabetic) {
                return Err("invalid PNG chunk type bytes".to_string());
            }
            let chunk_end = header_end
                .checked_add(chunk_len)
                .and_then(|v| v.checked_add(4))
                .ok_or_else(|| "PNG chunk end offset overflow".to_string())?;
            if chunk_end > bytes.len() {
                return Err("truncated PNG chunk payload or CRC".to_string());
            }
            if chunks_seen == 1 {
                if chunk_type != b"IHDR" || chunk_len != 13 {
                    return Err("PNG first chunk must be 13-byte IHDR".to_string());
                }
            } else if chunk_type == b"IHDR" {
                return Err("duplicate PNG IHDR chunk".to_string());
            }
            pos = chunk_end;
            if chunk_type == b"IDAT" {
                if idat_ended {
                    return Err("non-consecutive PNG IDAT chunks".to_string());
                }
                saw_idat = true;
                if chunk_len > 0 {
                    has_non_empty_idat = true;
                }
            } else if chunk_type == b"IEND" {
                if chunk_len != 0 {
                    return Err("invalid non-empty PNG IEND chunk".to_string());
                }
                saw_iend = true;
                break;
            } else if saw_idat {
                idat_ended = true;
            }
        }
        if !saw_iend {
            return Err("truncated PNG stream missing IEND chunk".to_string());
        }
        if !saw_idat {
            return Err("invalid PNG stream missing IDAT image data chunk".to_string());
        }
        if !has_non_empty_idat {
            return Err("invalid PNG stream with only empty zero-length IDAT chunk".to_string());
        }
    }

    Ok((width, height))
}

/// 解析 JPEG 帧头（P1-05：先严格校验完整 SOF segment 边界与组件表 `8 + 3 * components` 一致性再读宽高）
pub(super) fn parse_jpeg_dimensions(
    bytes: &[u8],
    is_prefix_only: bool,
) -> Result<(u32, u32), String> {
    if !has_image_magic(bytes, ImageFormat::Jpeg) || bytes.len() < 4 {
        return Err("missing JPEG SOI marker".to_string());
    }

    let mut pos = 2usize;
    let mut iterations = 0usize;
    while pos < bytes.len() && iterations < 4_096 {
        iterations += 1;
        if bytes[pos] != 0xFF {
            return Err("invalid JPEG marker alignment".to_string());
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            return Err("truncated JPEG marker".to_string());
        }
        let marker = bytes[pos];
        pos += 1;

        // 跳过无载荷独立标记（TEM / RST0..RST7 / SOI）
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        // EOI 或 SOS 到达前尚未找到 SOF，说明缺少有效帧头
        if marker == 0xD9 || marker == 0xDA || marker == 0x00 {
            return Err("missing JPEG SOF frame header".to_string());
        }

        if pos.checked_add(2).is_none_or(|end| end > bytes.len()) {
            return Err("truncated JPEG segment length".to_string());
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 {
            return Err("invalid JPEG segment length".to_string());
        }
        let seg_end = pos
            .checked_add(seg_len)
            .ok_or_else(|| "JPEG segment offset overflow".to_string())?;
        if seg_end > bytes.len() {
            return Err("truncated JPEG segment payload".to_string());
        }

        // 所有标准 SOF 标记（排除 0xC4 DHT、0xC8 JPG、0xCC DAC）
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if seg_len < 8 {
                return Err("truncated JPEG SOF segment header".to_string());
            }
            let precision = bytes[pos + 2];
            let height = u32::from(u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]));
            let components = usize::from(bytes[pos + 7]);
            if !matches!(precision, 8 | 12 | 16)
                || components == 0
                || components > 4
                || width == 0
                || height == 0
            {
                return Err("invalid JPEG SOF metadata or dimensions".to_string());
            }
            // P1-05：严格核对 SOF 段声明长度与组件表（每个组件占 3 字节）精确吻合且不截断
            let expected_seg_len = components
                .checked_mul(3)
                .and_then(|v| v.checked_add(8))
                .ok_or_else(|| "JPEG SOF component table length overflow".to_string())?;
            if seg_len != expected_seg_len {
                return Err("inconsistent JPEG SOF segment length for component table".to_string());
            }
            for comp_idx in 0..components {
                let comp_off = pos + 8 + comp_idx * 3;
                let sampling = bytes[comp_off + 1];
                if (sampling >> 4) == 0 || (sampling & 0x0F) == 0 {
                    return Err("invalid JPEG SOF component sampling factor".to_string());
                }
            }
            if !is_prefix_only && seg_end.checked_add(2).is_none_or(|end| end > bytes.len()) {
                return Err("truncated JPEG stream after SOF segment".to_string());
            }
            return Ok((width, height));
        }

        pos = seg_end;
    }

    Err("JPEG SOF header not found within scan limit".to_string())
}

/// 解析 WebP（VP8 / VP8L / VP8X 三种编码格式）像素尺寸并核验 RIFF 声明长度与实际字节边界（P1-05）
pub(super) fn parse_webp_dimensions(
    bytes: &[u8],
    is_prefix_only: bool,
) -> Result<(u32, u32), String> {
    if !has_image_magic(bytes, ImageFormat::Webp) || bytes.len() < 20 {
        return Err("missing or truncated WebP RIFF header".to_string());
    }
    let riff_size = usize::try_from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
        .map_err(|_| "WebP RIFF size exceeds usize".to_string())?;
    if riff_size < 12 {
        return Err("invalid WebP RIFF payload size".to_string());
    }
    let declared_end = 8usize
        .checked_add(riff_size)
        .ok_or_else(|| "WebP RIFF declared end overflow".to_string())?;
    if !is_prefix_only {
        if declared_end > bytes.len() {
            return Err("truncated WebP file shorter than RIFF declared size".to_string());
        }
        // 允许 RIFF 尾部至多 1 字节偶数对齐填充，超出说明声明长度与实际载荷矛盾
        if bytes.len() > declared_end.saturating_add(1) {
            return Err("WebP RIFF declared size inconsistent with actual byte length".to_string());
        }
    }
    let scan_limit = if is_prefix_only {
        bytes.len()
    } else {
        declared_end
    };

    let mut pos = 12usize;
    let mut chunks_seen = 0usize;
    let mut resolved_dims: Option<(u32, u32)> = None;
    while pos < scan_limit && chunks_seen < 256 {
        chunks_seen += 1;
        let data_start = pos
            .checked_add(8)
            .ok_or_else(|| "WebP chunk offset overflow".to_string())?;
        if data_start > scan_limit {
            return Err("truncated WebP chunk header".to_string());
        }
        let fourcc = &bytes[pos..pos + 4];
        let chunk_size = usize::try_from(u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]))
        .map_err(|_| "WebP chunk size exceeds usize".to_string())?;
        let chunk_data_end = data_start
            .checked_add(chunk_size)
            .ok_or_else(|| "WebP chunk end offset overflow".to_string())?;

        if !is_prefix_only && chunk_data_end > scan_limit {
            return Err("truncated WebP chunk payload".to_string());
        }

        if resolved_dims.is_none() {
            match fourcc {
                b"VP8X" => {
                    if chunk_size != 10
                        || data_start
                            .checked_add(10)
                            .is_none_or(|end| end > scan_limit)
                    {
                        return Err("invalid or truncated WebP VP8X chunk".to_string());
                    }
                    let w_minus_1 = u32::from(bytes[data_start + 4])
                        | (u32::from(bytes[data_start + 5]) << 8)
                        | (u32::from(bytes[data_start + 6]) << 16);
                    let h_minus_1 = u32::from(bytes[data_start + 7])
                        | (u32::from(bytes[data_start + 8]) << 8)
                        | (u32::from(bytes[data_start + 9]) << 16);
                    let width = w_minus_1
                        .checked_add(1)
                        .ok_or_else(|| "WebP VP8X width overflow".to_string())?;
                    let height = h_minus_1
                        .checked_add(1)
                        .ok_or_else(|| "WebP VP8X height overflow".to_string())?;
                    resolved_dims = Some((width, height));
                    if is_prefix_only {
                        return Ok((width, height));
                    }
                }
                b"VP8L" => {
                    if chunk_size < 5
                        || data_start.checked_add(5).is_none_or(|end| end > scan_limit)
                    {
                        return Err("truncated WebP VP8L chunk".to_string());
                    }
                    if bytes[data_start] != 0x2F {
                        return Err("invalid WebP VP8L signature byte".to_string());
                    }
                    let bits = u32::from_le_bytes([
                        bytes[data_start + 1],
                        bytes[data_start + 2],
                        bytes[data_start + 3],
                        bytes[data_start + 4],
                    ]);
                    if (bits >> 29) != 0 {
                        return Err("unsupported WebP VP8L version".to_string());
                    }
                    let width = (bits & 0x3FFF) + 1;
                    let height = ((bits >> 14) & 0x3FFF) + 1;
                    resolved_dims = Some((width, height));
                    if is_prefix_only {
                        return Ok((width, height));
                    }
                }
                b"VP8 " => {
                    if chunk_size < 10
                        || data_start
                            .checked_add(10)
                            .is_none_or(|end| end > scan_limit)
                    {
                        return Err("truncated WebP VP8 chunk".to_string());
                    }
                    // VP8 帧头最低位为 0 表示关键帧，随后 3 字节固定起始码 0x9D 0x01 0x2A
                    if (bytes[data_start] & 0x01) != 0
                        || bytes[data_start + 3] != 0x9D
                        || bytes[data_start + 4] != 0x01
                        || bytes[data_start + 5] != 0x2A
                    {
                        return Err("invalid WebP VP8 keyframe start code".to_string());
                    }
                    let raw_w = u16::from_le_bytes([bytes[data_start + 6], bytes[data_start + 7]]);
                    let raw_h = u16::from_le_bytes([bytes[data_start + 8], bytes[data_start + 9]]);
                    let width = u32::from(raw_w & 0x3FFF);
                    let height = u32::from(raw_h & 0x3FFF);
                    if width == 0 || height == 0 {
                        return Err("invalid zero WebP VP8 dimensions".to_string());
                    }
                    resolved_dims = Some((width, height));
                    if is_prefix_only {
                        return Ok((width, height));
                    }
                }
                _ => {}
            }
        }

        let pad = usize::from(!chunk_size.is_multiple_of(2));
        let next_pos = chunk_data_end
            .checked_add(pad)
            .ok_or_else(|| "WebP chunk next offset overflow".to_string())?;
        if !is_prefix_only && next_pos > scan_limit && chunk_data_end == scan_limit {
            break;
        }
        pos = next_pos;
    }

    resolved_dims.ok_or_else(|| "missing WebP VP8/VP8L/VP8X header chunk".to_string())
}
