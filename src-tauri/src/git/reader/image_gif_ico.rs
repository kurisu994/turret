//! GIF/ICO 图片帧与目录尺寸解析。

use super::{
    has_image_magic, parse_png_dimensions, ImageFormat, ParsedImageMetrics, MAX_GIF_FRAMES,
    MAX_ICO_DIRECTORY_ENTRIES, MAX_IMAGE_DECODE_PIXELS,
};

/// 跳过 GIF 子块序列（每块 1 字节长度前缀 + 载荷，遇到 0 字节终结块停止）
pub(super) fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> Result<usize, String> {
    let mut blocks = 0usize;
    while pos < bytes.len() && blocks < 65_536 {
        blocks += 1;
        let block_len = usize::from(bytes[pos]);
        pos += 1;
        if block_len == 0 {
            return Ok(pos);
        }
        let next = pos
            .checked_add(block_len)
            .ok_or_else(|| "GIF sub-block offset overflow".to_string())?;
        if next > bytes.len() {
            return Err("truncated GIF data sub-block".to_string());
        }
        pos = next;
    }
    Err("unterminated GIF sub-block sequence".to_string())
}

/// 解析 GIF（GIF87a / GIF89a）逻辑屏幕尺寸、完整块结构、帧数上限与累计解码像素预算（P1-04 / P1-05）
pub(super) fn parse_gif_dimensions(bytes: &[u8], is_prefix_only: bool) -> ParsedImageMetrics {
    if !has_image_magic(bytes, ImageFormat::Gif) || bytes.len() < 13 {
        return ParsedImageMetrics::Corrupted(
            "missing or truncated GIF logical screen descriptor".to_string(),
        );
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    if width == 0 || height == 0 {
        return ParsedImageMetrics::Corrupted("invalid zero GIF dimensions".to_string());
    }

    let screen_pixels = match u64::from(width).checked_mul(u64::from(height)) {
        Some(p) => p,
        None => {
            return ParsedImageMetrics::ExceedsDecodeBudget {
                width,
                height,
                reason: "GIF screen pixel count overflow".to_string(),
            }
        }
    };

    if is_prefix_only {
        return ParsedImageMetrics::Ok {
            width,
            height,
            total_decode_pixels: screen_pixels,
            unsafe_reason: None,
        };
    }

    let packed = bytes[10];
    let gct_bytes = if (packed & 0x80) != 0 {
        3usize << ((packed & 0x07) + 1)
    } else {
        0usize
    };
    let mut pos = match 13usize.checked_add(gct_bytes) {
        Some(end) if end <= bytes.len() => end,
        _ => {
            return ParsedImageMetrics::Corrupted("truncated GIF global color table".to_string());
        }
    };

    let mut frame_count = 0usize;
    let mut total_frame_pixels: u64 = 0;
    let mut saw_trailer = false;

    while pos < bytes.len() {
        let introducer = bytes[pos];
        pos += 1;
        match introducer {
            0x3B => {
                saw_trailer = true;
                break;
            }
            0x2C => {
                frame_count += 1;
                if frame_count > MAX_GIF_FRAMES {
                    return ParsedImageMetrics::ExceedsDecodeBudget {
                        width,
                        height,
                        reason: format!(
                            "GIF animation frame count exceeds limit ({MAX_GIF_FRAMES} frames); preview disabled"
                        ),
                    };
                }
                if pos.checked_add(9).is_none_or(|end| end > bytes.len()) {
                    return ParsedImageMetrics::Corrupted(
                        "truncated GIF image descriptor".to_string(),
                    );
                }
                let frame_w = u32::from(u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]));
                let frame_h = u32::from(u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]));
                let frame_packed = bytes[pos + 8];
                pos += 9;
                if frame_w == 0 || frame_h == 0 {
                    return ParsedImageMetrics::Corrupted(
                        "invalid zero GIF frame dimensions".to_string(),
                    );
                }
                let frame_pixels = match u64::from(frame_w).checked_mul(u64::from(frame_h)) {
                    Some(p) => p,
                    None => {
                        return ParsedImageMetrics::ExceedsDecodeBudget {
                            width,
                            height,
                            reason: "GIF frame pixel count overflow".to_string(),
                        };
                    }
                };
                total_frame_pixels = match total_frame_pixels.checked_add(frame_pixels) {
                    Some(acc) if acc <= MAX_IMAGE_DECODE_PIXELS => acc,
                    _ => {
                        return ParsedImageMetrics::ExceedsDecodeBudget {
                            width,
                            height,
                            reason: format!(
                                "GIF cumulative multi-frame pixels exceed decode budget ({MAX_IMAGE_DECODE_PIXELS} pixels); preview disabled"
                            ),
                        };
                    }
                };
                if (frame_packed & 0x80) != 0 {
                    let lct_bytes = 3usize << ((frame_packed & 0x07) + 1);
                    pos = match pos.checked_add(lct_bytes) {
                        Some(end) if end <= bytes.len() => end,
                        _ => {
                            return ParsedImageMetrics::Corrupted(
                                "truncated GIF local color table".to_string(),
                            );
                        }
                    };
                }
                if pos >= bytes.len() {
                    return ParsedImageMetrics::Corrupted(
                        "truncated GIF LZW code size".to_string(),
                    );
                }
                let lzw_min_code = bytes[pos];
                if !(2..=12).contains(&lzw_min_code) {
                    return ParsedImageMetrics::Corrupted(
                        "invalid GIF LZW min code size".to_string(),
                    );
                }
                pos += 1;
                pos = match skip_gif_sub_blocks(bytes, pos) {
                    Ok(next) => next,
                    Err(err) => return ParsedImageMetrics::Corrupted(err),
                };
            }
            0x21 => {
                if pos >= bytes.len() {
                    return ParsedImageMetrics::Corrupted(
                        "truncated GIF extension block".to_string(),
                    );
                }
                pos += 1;
                pos = match skip_gif_sub_blocks(bytes, pos) {
                    Ok(next) => next,
                    Err(err) => return ParsedImageMetrics::Corrupted(err),
                };
            }
            0x00 => {
                // 容忍规范外的零填充字节继续向后查找 Trailer
                continue;
            }
            _ => {
                return ParsedImageMetrics::Corrupted(
                    "invalid GIF block introducer byte".to_string(),
                );
            }
        }
    }

    if !saw_trailer {
        return ParsedImageMetrics::Corrupted(
            "truncated GIF stream missing 0x3B trailer".to_string(),
        );
    }

    ParsedImageMetrics::Ok {
        width,
        height,
        total_decode_pixels: total_frame_pixels.max(screen_pixels),
        unsafe_reason: None,
    }
}

/// 解析 ICO（ICONDIR + ICONDIRENTRY；核对条目上限、完整载荷边界、内嵌 PNG/DIB 头合法性与累计像素预算，P1-04 / P1-05）
pub(super) fn parse_ico_dimensions(bytes: &[u8], is_prefix_only: bool) -> ParsedImageMetrics {
    if !has_image_magic(bytes, ImageFormat::Ico) {
        return ParsedImageMetrics::Corrupted("missing ICO ICONDIR header".to_string());
    }
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if count == 0 {
        return ParsedImageMetrics::Corrupted("ICO contains zero directory entries".to_string());
    }
    if count > MAX_ICO_DIRECTORY_ENTRIES {
        let (hint_w, hint_h) = if bytes.len() >= 22 {
            let w = if bytes[6] == 0 {
                256
            } else {
                u32::from(bytes[6])
            };
            let h = if bytes[7] == 0 {
                256
            } else {
                u32::from(bytes[7])
            };
            (w, h)
        } else {
            (0, 0)
        };
        return ParsedImageMetrics::ExceedsDecodeBudget {
            width: hint_w,
            height: hint_h,
            reason: format!(
                "ICO entry count ({count}) exceeds limit ({MAX_ICO_DIRECTORY_ENTRIES} entries); preview disabled"
            ),
        };
    }
    let dir_bytes = match count.checked_mul(16) {
        Some(v) => v,
        None => return ParsedImageMetrics::Corrupted("ICO directory size overflow".to_string()),
    };
    let dir_end = match 6usize.checked_add(dir_bytes) {
        Some(v) => v,
        None => return ParsedImageMetrics::Corrupted("ICO header offset overflow".to_string()),
    };
    if dir_end > bytes.len() {
        return ParsedImageMetrics::Corrupted("truncated ICO ICONDIRENTRY table".to_string());
    }

    let mut best: Option<(u32, u32, u64)> = None;
    let mut total_pixels: u64 = 0;

    for i in 0..count {
        let entry_off = 6 + i * 16;
        let raw_w = bytes[entry_off];
        let raw_h = bytes[entry_off + 1];
        // ICO 规范：宽度或高度字段为 0 表示 256 像素
        let mut width = if raw_w == 0 { 256 } else { u32::from(raw_w) };
        let mut height = if raw_h == 0 { 256 } else { u32::from(raw_h) };
        let bytes_in_res = u64::from(u32::from_le_bytes([
            bytes[entry_off + 8],
            bytes[entry_off + 9],
            bytes[entry_off + 10],
            bytes[entry_off + 11],
        ]));
        let image_offset = u64::from(u32::from_le_bytes([
            bytes[entry_off + 12],
            bytes[entry_off + 13],
            bytes[entry_off + 14],
            bytes[entry_off + 15],
        ]));

        if bytes_in_res == 0 || image_offset < dir_end as u64 {
            return ParsedImageMetrics::Corrupted(
                "invalid ICO entry offset or byte count".to_string(),
            );
        }
        if !is_prefix_only {
            let entry_end = match image_offset.checked_add(bytes_in_res) {
                Some(end) if end <= bytes.len() as u64 => end,
                _ => {
                    return ParsedImageMetrics::Corrupted(
                        "ICO entry image payload exceeds file bounds".to_string(),
                    );
                }
            };
            let start_usize = match usize::try_from(image_offset) {
                Ok(v) => v,
                Err(_) => {
                    return ParsedImageMetrics::Corrupted(
                        "ICO entry offset exceeds usize".to_string(),
                    );
                }
            };
            let end_usize = match usize::try_from(entry_end) {
                Ok(v) => v,
                Err(_) => {
                    return ParsedImageMetrics::Corrupted(
                        "ICO entry end offset exceeds usize".to_string(),
                    );
                }
            };
            let entry_payload = &bytes[start_usize..end_usize];
            if has_image_magic(entry_payload, ImageFormat::Png) {
                match parse_png_dimensions(entry_payload, false) {
                    Ok((png_w, png_h)) => {
                        width = png_w;
                        height = png_h;
                    }
                    Err(err) => {
                        return ParsedImageMetrics::Corrupted(format!(
                            "corrupted PNG payload inside ICO entry #{i}: {err}"
                        ));
                    }
                }
            } else {
                // BMP DIB 载荷基础头校验（至少 40 字节 BITMAPINFOHEADER 且宽高有效）
                if entry_payload.len() < 40 {
                    return ParsedImageMetrics::Corrupted(format!(
                        "truncated BMP DIB payload inside ICO entry #{i}"
                    ));
                }
                let dib_size = u32::from_le_bytes([
                    entry_payload[0],
                    entry_payload[1],
                    entry_payload[2],
                    entry_payload[3],
                ]);
                let dib_w = i32::from_le_bytes([
                    entry_payload[4],
                    entry_payload[5],
                    entry_payload[6],
                    entry_payload[7],
                ]);
                let dib_h = i32::from_le_bytes([
                    entry_payload[8],
                    entry_payload[9],
                    entry_payload[10],
                    entry_payload[11],
                ]);
                if !matches!(dib_size, 40 | 52 | 56 | 108 | 124)
                    || (dib_size as usize) > entry_payload.len()
                    || dib_w <= 0
                    || dib_h == 0
                {
                    return ParsedImageMetrics::Corrupted(format!(
                        "invalid BMP DIB header inside ICO entry #{i}"
                    ));
                }
            }
        }

        let area = match u64::from(width).checked_mul(u64::from(height)) {
            Some(a) => a,
            None => {
                return ParsedImageMetrics::ExceedsDecodeBudget {
                    width,
                    height,
                    reason: "ICO entry pixel area overflow".to_string(),
                };
            }
        };
        total_pixels = match total_pixels.checked_add(area) {
            Some(acc) => acc,
            None => {
                return ParsedImageMetrics::ExceedsDecodeBudget {
                    width,
                    height,
                    reason: "ICO cumulative pixel budget overflow".to_string(),
                };
            }
        };

        let replace = match best {
            None => true,
            Some((best_w, _, best_area)) => {
                area > best_area || (area == best_area && width > best_w)
            }
        };
        if replace {
            best = Some((width, height, area));
        }
    }

    match best {
        Some((w, h, _)) => {
            if total_pixels > MAX_IMAGE_DECODE_PIXELS {
                return ParsedImageMetrics::ExceedsDecodeBudget {
                    width: w,
                    height: h,
                    reason: format!(
                        "ICO cumulative entry pixels ({total_pixels}) exceed decode budget ({MAX_IMAGE_DECODE_PIXELS}); preview disabled"
                    ),
                };
            }
            ParsedImageMetrics::Ok {
                width: w,
                height: h,
                total_decode_pixels: total_pixels,
                unsafe_reason: None,
            }
        }
        None => ParsedImageMetrics::Corrupted("no valid ICO entries found".to_string()),
    }
}
