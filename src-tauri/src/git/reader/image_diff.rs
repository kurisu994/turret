//! 图片 Diff 元数据构建、尺寸预算与侧评估。

use super::{
    compute_diff_source_fingerprint, has_image_magic, parse_dimensions_for_format, CachedFileDiff,
    CachedFileDiffPayload, CachedImageSide, DiffFingerprintMeta, DiffFingerprintPayload,
    ImageFormat, ImagePreviewBlob, LiveDiffSourceAnchor, MAX_IMAGE_DECODE_DIMENSION,
    MAX_IMAGE_DECODE_PIXELS, MAX_IMAGE_DECODE_RGBA_BYTES, MAX_IMAGE_PREVIEW_BYTES,
    MAX_IMAGE_PREVIEW_CACHE_BYTES,
};
use crate::ipc::DiffKind;
use crate::ipc::DiffRequest;
use crate::ipc::DiffTruncatedReason;
use crate::ipc::ImageSideMetadata;
use crate::ipc::RepoSnapshot;
use std::sync::Arc;

/// 单侧原始图片来源数据（区分 10 MiB 以内全量内存与超限仅保留 64 KiB 头部）
pub(super) enum RawImageSource {
    InMemory {
        bytes: Vec<u8>,
        byte_size: u64,
        fingerprint: String,
    },
    Oversized {
        prefix: Vec<u8>,
        byte_size: u64,
        fingerprint: String,
    },
}

impl RawImageSource {
    fn byte_size(&self) -> u64 {
        match self {
            Self::InMemory { byte_size, .. } | Self::Oversized { byte_size, .. } => *byte_size,
        }
    }

    fn fingerprint(&self) -> &str {
        match self {
            Self::InMemory { fingerprint, .. } | Self::Oversized { fingerprint, .. } => fingerprint,
        }
    }
}

/// 单侧图片解析与安全审计结果
pub(super) enum EvaluatedImageSide {
    /// 与扩展名对应魔数完全不匹配（伪装扩展名，非该格式图片）
    NotMatchingMagic { byte_size: u64, fingerprint: String },
    /// 合法且安全，可按消费方按需签发独立租约预览句柄
    Valid {
        width: u32,
        height: u32,
        byte_size: u64,
        fingerprint: String,
        preview_bytes: Vec<u8>,
    },
    /// 魔数匹配但超过压缩字节上限或解码内存预算（P1-04），禁用预览并保留宽高/字节数/指纹
    Oversized {
        width: u32,
        height: u32,
        byte_size: u64,
        fingerprint: String,
        diagnostic: String,
    },
    /// 魔数匹配但文件头损坏或截断，禁用预览并保留字节数/指纹
    Corrupted {
        byte_size: u64,
        fingerprint: String,
        diagnostic: String,
    },
    /// SVG 包含脚本、事件处理器、DTD/实体、动画或外部资源引用，禁用预览并保留宽高/字节数/指纹
    UnsafeSvg {
        width: u32,
        height: u32,
        byte_size: u64,
        fingerprint: String,
        diagnostic: String,
    },
}

impl EvaluatedImageSide {
    fn is_recognized_image(&self) -> bool {
        !matches!(self, Self::NotMatchingMagic { .. })
    }
}

/// 构造 `CachedFileDiff`（Image 分支）的完整上下文入参
pub(super) struct ImageDiffBuildInput<'a> {
    pub(super) snapshot: &'a RepoSnapshot,
    pub(super) request: &'a DiffRequest,
    pub(super) canonical_repo_path: String,
    pub(super) display_path: String,
    pub(super) source_anchor: LiveDiffSourceAnchor,
    pub(super) expected_format: ImageFormat,
    pub(super) old_source: Option<RawImageSource>,
    pub(super) new_source: Option<RawImageSource>,
    pub(super) old_mode: Option<String>,
    pub(super) new_mode: Option<String>,
    pub(super) old_path: Option<String>,
    pub(super) new_path: Option<String>,
}

/// 对双侧原始图片来源执行双重校验、解码内存预算校验与 SVG 安全审计（不预签发全局预览句柄，延迟至来源复核通过后再签发租约）
pub(super) fn try_build_cached_image_diff(
    input: ImageDiffBuildInput<'_>,
) -> Option<CachedFileDiff> {
    let ImageDiffBuildInput {
        snapshot,
        request,
        canonical_repo_path,
        display_path,
        source_anchor,
        expected_format,
        old_source,
        new_source,
        old_mode,
        new_mode,
        old_path,
        new_path,
    } = input;

    let old_eval = old_source.map(|src| evaluate_image_side(src, expected_format));
    let new_eval = new_source.map(|src| evaluate_image_side(src, expected_format));

    let any_recognized = old_eval
        .as_ref()
        .is_some_and(EvaluatedImageSide::is_recognized_image)
        || new_eval
            .as_ref()
            .is_some_and(EvaluatedImageSide::is_recognized_image);
    if !any_recognized {
        return None;
    }

    let mut any_oversized = false;
    let mut diagnostics: Vec<String> = Vec::new();
    let mut approx_blob_bytes = 0usize;

    let finalize_side = |eval_opt: Option<EvaluatedImageSide>,
                         side_label: &str,
                         oversized_flag: &mut bool,
                         diags: &mut Vec<String>,
                         mem_acc: &mut usize|
     -> Option<CachedImageSide> {
        let eval = eval_opt?;
        let fmt_str = expected_format.as_str().to_string();
        match eval {
            EvaluatedImageSide::Valid {
                width,
                height,
                byte_size,
                fingerprint,
                preview_bytes,
            } => {
                let preview_blob = if (preview_bytes.len() as u64) <= MAX_IMAGE_PREVIEW_BYTES
                    && preview_bytes.len() <= MAX_IMAGE_PREVIEW_CACHE_BYTES
                {
                    *mem_acc = mem_acc.saturating_add(preview_bytes.len());
                    Some(Arc::new(ImagePreviewBlob {
                        repo_id: snapshot.repo_id.clone(),
                        basis: request.basis,
                        state_version: snapshot.state_version,
                        index_version: snapshot.index_version,
                        fingerprint: fingerprint.clone(),
                        format: fmt_str.clone(),
                        mime_type: expected_format.mime_type().to_string(),
                        width,
                        height,
                        byte_size,
                        bytes: preview_bytes,
                    }))
                } else {
                    None
                };
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width,
                        height,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob,
                })
            }
            EvaluatedImageSide::Oversized {
                width,
                height,
                byte_size,
                fingerprint,
                diagnostic,
            } => {
                *oversized_flag = true;
                diags.push(format!("{side_label}: {diagnostic}"));
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width,
                        height,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob: None,
                })
            }
            EvaluatedImageSide::Corrupted {
                byte_size,
                fingerprint,
                diagnostic,
            } => {
                diags.push(format!("{side_label}: {diagnostic}"));
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width: 0,
                        height: 0,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob: None,
                })
            }
            EvaluatedImageSide::UnsafeSvg {
                width,
                height,
                byte_size,
                fingerprint,
                diagnostic,
            } => {
                diags.push(format!("{side_label}: {diagnostic}"));
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width,
                        height,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob: None,
                })
            }
            EvaluatedImageSide::NotMatchingMagic {
                byte_size,
                fingerprint,
            } => {
                diags.push(format!(
                    "{side_label}: image bytes do not match expected '{}' header",
                    expected_format.as_str()
                ));
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width: 0,
                        height: 0,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob: None,
                })
            }
        }
    };

    let old_side = finalize_side(
        old_eval,
        "old",
        &mut any_oversized,
        &mut diagnostics,
        &mut approx_blob_bytes,
    );
    let new_side = finalize_side(
        new_eval,
        "new",
        &mut any_oversized,
        &mut diagnostics,
        &mut approx_blob_bytes,
    );

    let total_bytes_u64 = new_side
        .as_ref()
        .map(|s| s.metadata.byte_size)
        .or_else(|| old_side.as_ref().map(|s| s.metadata.byte_size))
        .unwrap_or(0);
    let total_bytes = usize::try_from(total_bytes_u64).unwrap_or(usize::MAX);

    let fp_meta = DiffFingerprintMeta {
        kind: DiffKind::Image,
        old_mode: old_mode.as_deref(),
        new_mode: new_mode.as_deref(),
        old_path: old_path.as_deref(),
        new_path: new_path.as_deref(),
    };
    let fp_payload = DiffFingerprintPayload::ImagePair {
        old_fingerprint: old_side.as_ref().map(|s| s.metadata.fingerprint.clone()),
        old_byte_size: old_side.as_ref().map_or(0, |s| s.metadata.byte_size),
        new_fingerprint: new_side.as_ref().map(|s| s.metadata.fingerprint.clone()),
        new_byte_size: new_side.as_ref().map_or(0, |s| s.metadata.byte_size),
    };
    let source_fingerprint = compute_diff_source_fingerprint(
        snapshot,
        request,
        &canonical_repo_path,
        &fp_meta,
        &fp_payload,
    );

    let truncated_reasons = if any_oversized {
        vec![DiffTruncatedReason::MaxBytes]
    } else {
        Vec::new()
    };
    let diagnostic_text = if diagnostics.is_empty() {
        None
    } else {
        Some(diagnostics.join("; "))
    };
    let approx_memory_bytes = diagnostic_text
        .as_ref()
        .map_or(0, String::len)
        .saturating_add(approx_blob_bytes)
        .saturating_add(512);

    Some(CachedFileDiff {
        canonical_repo_path,
        display_path,
        source_anchor,
        source_fingerprint,
        kind: DiffKind::Image,
        total_lines: 0,
        total_bytes,
        max_line_chars: 0,
        summary_only: any_oversized,
        truncated_reasons,
        old_mode,
        new_mode,
        old_path,
        new_path,
        hunk_count: 0,
        approx_memory_bytes,
        payload: CachedFileDiffPayload::Image {
            old_side,
            new_side,
            diagnostic_text,
        },
    })
}

/// 纯 Rust 图片头部与资源预算解析统一返回形态
pub(super) enum ParsedImageMetrics {
    Ok {
        width: u32,
        height: u32,
        total_decode_pixels: u64,
        unsafe_reason: Option<String>,
    },
    ExceedsDecodeBudget {
        width: u32,
        height: u32,
        reason: String,
    },
    Corrupted(String),
}

/// 使用 `checked_mul` 严格校验图片最大边长、单图/累计像素数与估算 RGBA 解码字节预算（P1-04）
pub(super) fn check_image_decode_budget(
    format: ImageFormat,
    width: u32,
    height: u32,
    total_decode_pixels: u64,
) -> Result<(), String> {
    if width > MAX_IMAGE_DECODE_DIMENSION || height > MAX_IMAGE_DECODE_DIMENSION {
        return Err(format!(
            "Image '{}' dimensions ({width}x{height}) exceed max dimension budget ({MAX_IMAGE_DECODE_DIMENSION}px); preview disabled",
            format.as_str()
        ));
    }

    let single_pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| {
            format!(
                "Image '{}' pixel count overflow ({width}x{height}); preview disabled",
                format.as_str()
            )
        })?;
    let effective_pixels = total_decode_pixels.max(single_pixels);
    if effective_pixels > MAX_IMAGE_DECODE_PIXELS {
        return Err(format!(
            "Image '{}' pixel budget ({effective_pixels} pixels) exceeds max decode pixel limit ({MAX_IMAGE_DECODE_PIXELS}); preview disabled",
            format.as_str()
        ));
    }

    let rgba_bytes = effective_pixels.checked_mul(4).ok_or_else(|| {
        format!(
            "Image '{}' RGBA decode byte budget overflow; preview disabled",
            format.as_str()
        )
    })?;
    if rgba_bytes > MAX_IMAGE_DECODE_RGBA_BYTES {
        return Err(format!(
            "Image '{}' estimated RGBA decode memory ({rgba_bytes} bytes) exceeds limit ({MAX_IMAGE_DECODE_RGBA_BYTES} bytes); preview disabled",
            format.as_str()
        ));
    }

    Ok(())
}

/// 评估单侧图片的魔数、尺寸、压缩字节上限、解码内存预算与 SVG 安全策略
pub(super) fn evaluate_image_side(
    source: RawImageSource,
    expected: ImageFormat,
) -> EvaluatedImageSide {
    let byte_size = source.byte_size();
    let fingerprint = source.fingerprint().to_string();

    match source {
        RawImageSource::Oversized { prefix, .. } => {
            if !has_image_magic(&prefix, expected) {
                return EvaluatedImageSide::NotMatchingMagic {
                    byte_size,
                    fingerprint,
                };
            }
            let (width, height) = match parse_dimensions_for_format(&prefix, expected, true) {
                ParsedImageMetrics::Ok { width, height, .. }
                | ParsedImageMetrics::ExceedsDecodeBudget { width, height, .. } => (width, height),
                ParsedImageMetrics::Corrupted(_) => (0, 0),
            };
            EvaluatedImageSide::Oversized {
                width,
                height,
                byte_size,
                fingerprint,
                diagnostic: format!(
                    "Image '{}' ({byte_size} bytes) exceeds preview byte limit ({MAX_IMAGE_PREVIEW_BYTES} bytes); preview disabled",
                    expected.as_str()
                ),
            }
        }
        RawImageSource::InMemory { bytes, .. } => {
            if !has_image_magic(&bytes, expected) {
                return EvaluatedImageSide::NotMatchingMagic {
                    byte_size,
                    fingerprint,
                };
            }
            match parse_dimensions_for_format(&bytes, expected, false) {
                ParsedImageMetrics::Ok {
                    width,
                    height,
                    total_decode_pixels,
                    unsafe_reason,
                } => {
                    if let Some(reason) = unsafe_reason {
                        return EvaluatedImageSide::UnsafeSvg {
                            width,
                            height,
                            byte_size,
                            fingerprint,
                            diagnostic: reason,
                        };
                    }
                    if let Err(budget_reason) =
                        check_image_decode_budget(expected, width, height, total_decode_pixels)
                    {
                        return EvaluatedImageSide::Oversized {
                            width,
                            height,
                            byte_size,
                            fingerprint,
                            diagnostic: budget_reason,
                        };
                    }
                    EvaluatedImageSide::Valid {
                        width,
                        height,
                        byte_size,
                        fingerprint,
                        preview_bytes: bytes,
                    }
                }
                ParsedImageMetrics::ExceedsDecodeBudget {
                    width,
                    height,
                    reason,
                } => EvaluatedImageSide::Oversized {
                    width,
                    height,
                    byte_size,
                    fingerprint,
                    diagnostic: reason,
                },
                ParsedImageMetrics::Corrupted(reason) => EvaluatedImageSide::Corrupted {
                    byte_size,
                    fingerprint,
                    diagnostic: format!(
                        "Corrupted '{}' image header ({reason}); preview disabled",
                        expected.as_str()
                    ),
                },
            }
        }
    }
}
