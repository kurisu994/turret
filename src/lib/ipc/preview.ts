// 受限 turret-preview 图片预览协议 URL 构造与原始字节拉取

import { normalizeCommandError } from './errors';
import type { CommandError, CommandErrorCode } from './errors';
import type { DiffBasis } from './diff';
import type { PlatformTarget } from './models';

/** 受限二进制图片预览协议查询参数（与 Rust turret-preview 协议 100% 对齐） */
export interface TurretPreviewFetchParams {
  handle: string;
  repoId: string;
  basis: DiffBasis;
  stateVersion: number;
  indexVersion: number;
  side: 'old' | 'new';
  fingerprint: string;
}

/** 受限图片预览协议拉取结果（原始字节与服务端 Content-Type） */
export interface TurretPreviewFetchResult {
  bytes: Uint8Array;
  contentType: string | null;
}

/** 检测宿主是否为 Windows 平台（用于决定自定义协议在 WebView2 下的本地虚拟域名形态） */
function isWindowsHostPlatform(platformOverride?: PlatformTarget): boolean {
  if (platformOverride !== undefined) {
    return platformOverride === 'windows';
  }
  if (typeof navigator === 'undefined') {
    return false;
  }
  const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
  return /Win/i.test(source);
}

/** 拼装受限 turret-preview 协议 URL（macOS/Linux 使用 turret-preview://localhost，Windows WebView2 使用 http://turret-preview.localhost） */
export function buildTurretPreviewUrl(
  params: TurretPreviewFetchParams,
  options?: { platform?: PlatformTarget },
): string {
  const origin = isWindowsHostPlatform(options?.platform)
    ? 'http://turret-preview.localhost'
    : 'turret-preview://localhost';
  const query = [
    `handle=${encodeURIComponent(params.handle)}`,
    `repoId=${encodeURIComponent(params.repoId)}`,
    `basis=${encodeURIComponent(params.basis)}`,
    `stateVersion=${encodeURIComponent(String(params.stateVersion))}`,
    `indexVersion=${encodeURIComponent(String(params.indexVersion))}`,
    `side=${encodeURIComponent(params.side)}`,
    `fingerprint=${encodeURIComponent(params.fingerprint)}`,
  ].join('&');
  return `${origin}/image?${query}`;
}

/** 经受限 turret-preview 协议拉取单侧图片原始字节与 Content-Type（由消费端进一步执行安全审计与 Blob URL 创建） */
export async function fetchTurretPreviewBytes(
  params: TurretPreviewFetchParams,
  options?: {
    platform?: PlatformTarget;
    fetchImpl?: typeof fetch;
  },
): Promise<TurretPreviewFetchResult> {
  const fetchFn = options?.fetchImpl ?? (typeof fetch === 'function' ? fetch : null);
  if (fetchFn === null) {
    const err: CommandError = {
      code: 'NotImplemented',
      message: 'Fetch API is unavailable for turret-preview protocol requests.',
      retryable: false,
      details: { handle: params.handle },
    };
    throw err;
  }

  const url = buildTurretPreviewUrl(params, { platform: options?.platform });
  let response: Response;
  try {
    response = await fetchFn(url, {
      method: 'GET',
      cache: 'no-store',
    });
  } catch (err) {
    throw normalizeCommandError(err);
  }

  if (!response.ok) {
    const code: CommandErrorCode =
      response.status === 404
        ? 'StaleState'
        : response.status === 400 || response.status === 403
          ? 'InvalidInput'
          : 'IoError';
    const err: CommandError = {
      code,
      message: `Image preview request failed with status ${response.status}`,
      retryable: response.status >= 500,
      details: {
        status: response.status,
        handle: params.handle,
        side: params.side,
        basis: params.basis,
      },
    };
    throw err;
  }

  const buffer = await response.arrayBuffer();
  const rawContentType = response.headers.get('content-type');
  const contentType =
    rawContentType !== null && rawContentType.trim().length > 0
      ? rawContentType.split(';')[0].trim().toLowerCase()
      : null;

  return {
    bytes: new Uint8Array(buffer),
    contentType,
  };
}
