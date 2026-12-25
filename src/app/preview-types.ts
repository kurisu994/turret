// 图片预览解析/释放类型契约（与 ImageDiff.svelte 导出的公开接口结构保持一致，供 TS 领域模块复用）
import type { DiffBasis } from '$lib/ipc';

/** 单侧图片预览请求上下文 */
export interface ImagePreviewRequestContext {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  stateVersion: number;
  indexVersion: number;
  side: 'old' | 'new';
  fingerprint: string;
  previewHandle: string;
  format: string;
}

/** 单侧图片预览可选响应元信息 */
export interface ImagePreviewPayloadMetadata {
  repoId?: string;
  basis?: DiffBasis;
  side?: 'old' | 'new';
  fingerprint?: string;
  previewHandle?: string;
  format?: string;
  width?: number;
  height?: number;
  byteSize?: number;
}

/** resolvePreview 拉取到的单侧原始二进制图片载荷 */
export interface ResolvePreviewResult {
  bytes: Uint8Array | ArrayBuffer;
  mimeType?: string;
  contentType?: string;
  metadata?: ImagePreviewPayloadMetadata;
}

/** 按上下文异步拉取单侧图片原始字节的执行器签名 */
export type ImagePreviewResolver = (
  ctx: ImagePreviewRequestContext,
) => Promise<ResolvePreviewResult | null>;

/** 释放不再使用的后端图片预览句柄回调签名 */
export type ImagePreviewReleaser = (
  previewHandle: string,
  ctx?: { repoId?: string },
) => void | Promise<void>;
