import {
  fetchTurretPreviewBytes,
  isTauriRuntime,
  type PlatformTarget,
} from '$lib/ipc';
import type {
  ImagePreviewRequestContext,
  ImagePreviewResolver,
  ResolvePreviewResult,
} from './preview-types';

// 受限 turret-preview 协议图片预览字节解析器（P0-01）。

  /**
   * 构造生产图片预览字节解析器（P0-01）：
   * - 在 Tauri 运行时（或测试注入 fetchImpl）经受限 turret-preview 协议拉取实际二进制字节与 Content-Type；
   * - 交由 ImageDiff.svelte 统一完成魔数/SVG 安全审计与 Blob URL 创建，绝不回传裸 blob: URL。
   */
  export function createProductionImagePreviewResolver(options?: {
    platform?: PlatformTarget;
    fetchImpl?: typeof fetch;
    fallbackResolver?: ImagePreviewResolver;
  }): ImagePreviewResolver {
    return async (
      ctx: ImagePreviewRequestContext,
    ): Promise<ResolvePreviewResult | null> => {
      if (options?.fallbackResolver !== undefined) {
        return await options.fallbackResolver(ctx);
      }
      if (!isTauriRuntime() && options?.fetchImpl === undefined) {
        return null;
      }
      const fetched = await fetchTurretPreviewBytes(
        {
          handle: ctx.previewHandle,
          repoId: ctx.repoId,
          basis: ctx.basis,
          stateVersion: ctx.stateVersion,
          indexVersion: ctx.indexVersion,
          side: ctx.side,
          fingerprint: ctx.fingerprint,
        },
        {
          platform: options?.platform,
          fetchImpl: options?.fetchImpl,
        },
      );
      return {
        bytes: fetched.bytes,
        contentType: fetched.contentType ?? undefined,
        metadata: {
          repoId: ctx.repoId,
          basis: ctx.basis,
          side: ctx.side,
          fingerprint: ctx.fingerprint,
          previewHandle: ctx.previewHandle,
          format: ctx.format,
          byteSize: fetched.bytes.byteLength,
        },
      };
    };
  }
