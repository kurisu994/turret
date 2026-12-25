import { IPC_COMMANDS, getIpcTransportAdapter, invokeCommand, isTauriRuntime } from '$lib/ipc';
import type { DiffBasis, DiffResponse, ImageDiffMetadata, ImageSideMetadata } from '$lib/ipc';
import { formatByteSize } from './unifiedDiffFormat';

/** 支持可视化并排预览的六类图片格式常量（含 jpg/jpeg 双扩展名） */
export const SUPPORTED_IMAGE_FORMATS = [
  'png',
  'jpg',
  'jpeg',
  'svg',
  'webp',
  'gif',
  'ico',
] as const;

export const SUPPORTED_IMAGE_FORMAT_SET: ReadonlySet<string> = new Set<string>(
  SUPPORTED_IMAGE_FORMATS,
);

/** 单侧图片预览异步请求上下文（绑定完整仓库/路径/基准/版本/指纹与句柄） */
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

/** 单侧图片预览可选响应元信息（若返回，组件将校验其与当前请求上下文一致性） */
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

/** resolvePreview 拉取到的单侧原始二进制图片载荷（组件内部统一校验/审计后创建 Object URL） */
export interface ResolvePreviewResult {
  /** 实际图片二进制字节（非空；SVG 按严格 UTF-8 解码审计，位图校验真实魔数） */
  bytes: Uint8Array | ArrayBuffer;
  /** 媒体 MIME 类型（如 'image/png'、'image/svg+xml'） */
  mimeType?: string;
  /** HTTP/协议 Content-Type 别名（如 'image/png; charset=...'），与 mimeType 二选一即可 */
  contentType?: string;
  /** 可选对账元数据 */
  metadata?: ImagePreviewPayloadMetadata;
}

/** 兼容历史命名的类型别名，统一收口到二进制载荷 ResolvePreviewResult */
export type ImagePreviewResolvedSource = ResolvePreviewResult;

/**
 * 外部同步注入（previewSources）允许的输入类型：
 * - 推荐传 `ResolvePreviewResult`（原始二进制字节 + mimeType/contentType）；
 * - 亦兼容合法 `data:image/*` 字符串（内部会先解码为真实字节再走同一审计流）；
 * - 严禁直接传未经字节审计的裸 `blob:` 或外部协议字符串（一律拦截）。
 */
export type ImagePreviewSourceInput = ResolvePreviewResult | string;

/** 按上下文异步拉取单侧图片原始字节的执行器签名 */
export type ImagePreviewResolver = (
  ctx: ImagePreviewRequestContext,
) => Promise<ResolvePreviewResult | null>;

/** 释放不再使用的后端图片预览句柄回调签名 */
export type ImagePreviewReleaser = (
  previewHandle: string,
  ctx?: { repoId?: string },
) => void | Promise<void>;

/** SVG 安全审计结果 */
export interface SvgSecurityValidationResult {
  safe: boolean;
  reason: string | null;
  violations: string[];
}

/** 单侧图片二进制载荷完整审计结果 */
export interface ImagePreviewAuditResult {
  safe: boolean;
  /** 失败分类：安全拦截（blocked）或字节损坏/空载荷（error） */
  failureKind: 'blocked' | 'error' | null;
  reason: string | null;
  violations: string[];
  canonicalMime: string | null;
  sanitizedBytes: Uint8Array | null;
}

/** 图片新旧对比变化摘要 */
export interface ImageDeltaSummary {
  changeKind: 'modified' | 'added' | 'deleted' | 'empty';
  byteDelta: number | null;
  byteDeltaPercent: number | null;
  byteDeltaText: string;
  dimensionChangeText: string;
}

/** ImageDiff 组件入参契约 */
export interface ImageDiffProps {
  diff: DiffResponse;
  resolvePreview?: ImagePreviewResolver;
  releasePreview?: ImagePreviewReleaser;
  previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>;
}

/** 单侧图片预览渲染态枚举 */
export type ImagePreviewSideStatus =
  | 'missing'
  | 'idle'
  | 'loading'
  | 'ready'
  | 'blocked'
  | 'error';

/** 迟到句柄响应丢弃原因分类 */
export type ImagePreviewStaleDropReason =
  | 'disposed'
  | 'missing_session'
  | 'repo_mismatch'
  | 'path_mismatch'
  | 'basis_mismatch'
  | 'stale_state_version'
  | 'stale_index_version'
  | 'fingerprint_mismatch'
  | 'handle_mismatch'
  | 'generation_mismatch';

/** 单侧图片预览只读状态 */
export interface ImagePreviewSideState {
  side: 'old' | 'new';
  status: ImagePreviewSideStatus;
  metadata: ImageSideMetadata | null;
  src: string | null;
  errorMessage: string | null;
  securityViolations: string[];
  previewHandle: string | null;
  fingerprint: string | null;
}

/** 当前激活图片预览会话身份快照 */
export interface ImagePreviewSessionContext {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  stateVersion: number;
  indexVersion: number;
  sourceFingerprint: string;
}

/** 预览会话管理器对外只读状态快照 */
export interface ImagePreviewSessionState {
  activeContext: ImagePreviewSessionContext | null;
  oldSide: ImagePreviewSideState;
  newSide: ImagePreviewSideState;
  generation: number;
  activeHandles: string[];
  releasedHandles: string[];
  revokedObjectUrls: string[];
  droppedStaleCount: number;
  lastDroppedReason: ImagePreviewStaleDropReason | null;
  disposed: boolean;
}

/** 创建图片预览会话管理器选项 */
export interface ImagePreviewSessionManagerOptions {
  resolvePreview?: ImagePreviewResolver;
  releasePreview?: ImagePreviewReleaser;
  createObjectUrl?: (blob: Blob) => string;
  revokeObjectUrl?: (url: string) => void;
}

/** 图片预览会话生命周期管理器接口 */
export interface ImagePreviewSessionManager {
  getState(): ImagePreviewSessionState;
  subscribe(listener: (state: ImagePreviewSessionState) => void): () => void;
  sync(
    diff: DiffResponse | null,
    previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>,
  ): Promise<void>;
  markImageLoadError(
    side: 'old' | 'new',
    previewHandle: string | null,
    reason?: string,
  ): void;
  releaseAll(): Promise<void>;
  dispose(): Promise<void>;
}

/** 图片混合改动（重命名 / 权限变化）头部元信息 */
export interface ImageMixedHeaderMeta {
  hasRename: boolean;
  renameText: string | null;
  hasModeChange: boolean;
  modeChangeText: string | null;
}

/** 计算图片新旧字节体积增减与百分比变化文案 */
export function formatImageByteDelta(
  oldBytes: number | null,
  newBytes: number | null,
): { delta: number | null; percent: number | null; text: string } {
  const safeOld =
    typeof oldBytes === 'number' && Number.isFinite(oldBytes) && oldBytes >= 0
      ? oldBytes
      : null;
  const safeNew =
    typeof newBytes === 'number' && Number.isFinite(newBytes) && newBytes >= 0
      ? newBytes
      : null;

  if (safeOld === null && safeNew === null) {
    return { delta: null, percent: null, text: '无体积信息' };
  }
  if (safeOld === null && safeNew !== null) {
    return {
      delta: safeNew,
      percent: null,
      text: `+${formatByteSize(safeNew)}（新增）`,
    };
  }
  if (safeOld !== null && safeNew === null) {
    return {
      delta: -safeOld,
      percent: null,
      text: `-${formatByteSize(safeOld)}（已删除）`,
    };
  }

  if (safeOld === null || safeNew === null) {
    return { delta: null, percent: null, text: '无体积信息' };
  }

  const delta = safeNew - safeOld;

  if (delta === 0) {
    return {
      delta: 0,
      percent: 0,
      text: '0 B (0.0%)',
    };
  }

  const sign = delta > 0 ? '+' : '-';
  const absText = formatByteSize(Math.abs(delta));
  if (safeOld === 0) {
    return {
      delta,
      percent: null,
      text: `${sign}${absText}（旧版本为空）`,
    };
  }

  const percent = (delta / safeOld) * 100;
  const percentSign = percent > 0 ? '+' : '-';
  return {
    delta,
    percent,
    text: `${sign}${absText} (${percentSign}${Math.abs(percent).toFixed(1)}%)`,
  };
}

/** 计算图片新旧对比的变更类型、尺寸变化与体积变化摘要 */
export function computeImageDeltaSummary(
  imageDiff: ImageDiffMetadata | null,
): ImageDeltaSummary {
  const oldSide = imageDiff?.oldSide ?? null;
  const newSide = imageDiff?.newSide ?? null;

  if (oldSide === null && newSide === null) {
    return {
      changeKind: 'empty',
      byteDelta: null,
      byteDeltaPercent: null,
      byteDeltaText: '无体积信息',
      dimensionChangeText: '无尺寸信息',
    };
  }

  const byteInfo = formatImageByteDelta(
    oldSide?.byteSize ?? null,
    newSide?.byteSize ?? null,
  );

  if (oldSide === null && newSide !== null) {
    const dimText =
      newSide.width > 0 && newSide.height > 0
        ? `新增 ${newSide.width} × ${newSide.height}`
        : '新增（尺寸未知）';
    return {
      changeKind: 'added',
      byteDelta: byteInfo.delta,
      byteDeltaPercent: byteInfo.percent,
      byteDeltaText: byteInfo.text,
      dimensionChangeText: dimText,
    };
  }

  if (oldSide !== null && newSide === null) {
    const dimText =
      oldSide.width > 0 && oldSide.height > 0
        ? `已删除（原 ${oldSide.width} × ${oldSide.height}）`
        : '已删除（原尺寸未知）';
    return {
      changeKind: 'deleted',
      byteDelta: byteInfo.delta,
      byteDeltaPercent: byteInfo.percent,
      byteDeltaText: byteInfo.text,
      dimensionChangeText: dimText,
    };
  }

  if (oldSide === null || newSide === null) {
    return {
      changeKind: 'empty',
      byteDelta: null,
      byteDeltaPercent: null,
      byteDeltaText: '无体积信息',
      dimensionChangeText: '无尺寸信息',
    };
  }

  const oldHasDims = oldSide.width > 0 && oldSide.height > 0;
  const newHasDims = newSide.width > 0 && newSide.height > 0;

  let dimensionChangeText: string;
  if (!oldHasDims || !newHasDims) {
    const oldDim = oldHasDims ? `${oldSide.width} × ${oldSide.height}` : '尺寸未知';
    const newDim = newHasDims ? `${newSide.width} × ${newSide.height}` : '尺寸未知';
    dimensionChangeText = `${oldDim} → ${newDim}`;
  } else if (oldSide.width === newSide.width && oldSide.height === newSide.height) {
    dimensionChangeText = `${newSide.width} × ${newSide.height}（尺寸未变）`;
  } else {
    const dw = newSide.width - oldSide.width;
    const dh = newSide.height - oldSide.height;
    const dwStr = dw === 0 ? '±0' : `${dw > 0 ? '+' : ''}${dw}`;
    const dhStr = dh === 0 ? '±0' : `${dh > 0 ? '+' : ''}${dh}`;
    dimensionChangeText = `${oldSide.width} × ${oldSide.height} → ${newSide.width} × ${newSide.height} (${dwStr}, ${dhStr})`;
  }

  return {
    changeKind: 'modified',
    byteDelta: byteInfo.delta,
    byteDeltaPercent: byteInfo.percent,
    byteDeltaText: byteInfo.text,
    dimensionChangeText,
  };
}

/** 默认后端图片预览句柄释放器：经 action_dispatch 触发 media.release，非 Tauri 环境安全静默忽略 */
export async function defaultReleaseImagePreview(
  previewHandle: string,
  ctx?: { repoId?: string },
): Promise<void> {
  if (typeof previewHandle !== 'string' || previewHandle.trim().length === 0) {
    return;
  }
  if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
    return;
  }
  try {
    await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
      actionId: `media.release:${previewHandle}`,
      repoId: ctx?.repoId ?? null,
    });
  } catch {
    // 释放失败或非 Tauri 预览环境安全静默忽略，绝不阻断切换与卸载
  }
}
