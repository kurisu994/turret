//! 图片解码、SVG 审计与预览缓存安全上限。

/// 图片预览与元数据解析单侧字节硬上限（10 MiB）
pub const MAX_IMAGE_PREVIEW_BYTES: u64 = 10 * 1024 * 1024;

/// 图片解码内存预算硬上限（防止小体积压缩炸弹触发巨量 RGBA 解码分配）
pub const MAX_IMAGE_DECODE_DIMENSION: u32 = 16_384;

pub const MAX_IMAGE_DECODE_PIXELS: u64 = 64_000_000;

pub const MAX_IMAGE_DECODE_RGBA_BYTES: u64 = 256 * 1024 * 1024;

pub(super) const MAX_ICO_DIRECTORY_ENTRIES: usize = 64;

pub(super) const MAX_GIF_FRAMES: usize = 1_024;

/// SVG 安全审计与线性复杂度保护硬上限
pub(super) const MAX_SVG_ENTITY_SCAN_WINDOW: usize = 64;

pub(super) const MAX_SVG_ELEMENTS: usize = 20_000;

pub(super) const MAX_SVG_ATTRIBUTES: usize = 80_000;

pub(super) const MAX_SVG_STYLE_BLOCKS: usize = 256;

pub(super) const MAX_SVG_STYLE_TOTAL_BYTES: usize = 512 * 1024;

pub(super) const MAX_SVG_AUDIT_BYTES: usize = 4 * 1024 * 1024;

/// 超限图片仅嗅探魔数与头部尺寸时的有界前缀大小（64 KiB）
pub(super) const IMAGE_HEADER_SNIFF_BYTES: usize = 64 * 1024;

/// 超限图片流式计算完整指纹时的硬读取上限（256 MiB），防止极端恶意巨型对象导致长时间阻塞
pub(super) const MAX_OVERSIZED_IMAGE_HASH_BYTES: u64 = 256 * 1024 * 1024;

/// 进程级安全图片预览缓存的共享字节预算、共享对象上限与独立租约上限
pub(super) const MAX_IMAGE_PREVIEW_CACHE_BYTES: usize = 32 * 1024 * 1024;

pub(super) const MAX_IMAGE_PREVIEW_ENTRIES: usize = 64;

pub(super) const MAX_IMAGE_PREVIEW_LEASES: usize = 256;
