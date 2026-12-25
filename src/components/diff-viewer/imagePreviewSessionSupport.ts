import type { DiffResponse, ImageSideMetadata } from '$lib/ipc';
import { formatByteSize } from './unifiedDiffFormat';
import type {
  ImagePreviewRequestContext,
  ImagePreviewPayloadMetadata,
  ImagePreviewSourceInput,
  ImagePreviewAuditResult,
  ImagePreviewSideState,
  ImagePreviewSessionState,
  ImageMixedHeaderMeta,
} from './imagePreviewModel';
import { encodeBytesToBase64, isSupportedImageFormat } from './imagePreviewEncoding';
import { auditImagePreviewPayload, decodeSafeDataImageUriToPayload } from './imagePreviewAudit';

/** 默认 Object URL 创建器（仅基于已通过审计的实际字节构建 Blob URL） */
export function defaultCreateObjectUrl(blob: Blob): string {
  if (typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') {
    throw new Error('当前运行环境不支持 URL.createObjectURL');
  }
  return URL.createObjectURL(blob);
}

/** 默认 Object URL 回收器（仅在存在 URL.revokeObjectURL 的运行时回收 blob: URL） */
export function defaultRevokeObjectUrl(url: string): void {
  if (
    typeof URL !== 'undefined' &&
    typeof URL.revokeObjectURL === 'function' &&
    url.startsWith('blob:')
  ) {
    try {
      URL.revokeObjectURL(url);
    } catch {
      // 安全静默忽略无效 URL 回收异常
    }
  }
}

/** 格式化单侧图片元信息摘要行 */
export function formatSideMetaLine(side: ImageSideMetadata): string {
  const dimText =
    side.width > 0 && side.height > 0 ? `${side.width} × ${side.height}` : '尺寸未知';
  return `${side.format.toUpperCase()} · ${dimText} · ${formatByteSize(side.byteSize)}`;
}

/** 将 Git 权限位转为简明中文描述（用于混合改动头栏徽标） */
export function formatCompactModeLabel(mode: string | null): string {
  switch (mode) {
    case '100644':
      return '100644（普通文件）';
    case '100755':
      return '100755（可执行文件）';
    case '120000':
      return '120000（符号链接）';
    case '160000':
      return '160000（Git 子模块）';
    case null:
      return '无';
    default:
      return mode;
  }
}

/** 提取混合改动（图片同时伴随路径重命名或权限位变化）的头栏元信息 */
export function buildImageMixedHeaderMeta(diff: DiffResponse): ImageMixedHeaderMeta {
  const hasRename =
    diff.oldPath !== null &&
    diff.newPath !== null &&
    diff.oldPath.length > 0 &&
    diff.newPath.length > 0 &&
    diff.oldPath !== diff.newPath;
  const renameText = hasRename ? `${diff.oldPath} → ${diff.newPath}` : null;

  const hasModeChange =
    diff.oldMode !== null &&
    diff.newMode !== null &&
    diff.oldMode !== diff.newMode;
  const modeChangeText = hasModeChange
    ? `${formatCompactModeLabel(diff.oldMode)} → ${formatCompactModeLabel(diff.newMode)}`
    : null;

  return {
    hasRename,
    renameText,
    hasModeChange,
    modeChangeText,
  };
}

/** 从后端 contentText 诊断字符串中提取指定侧（old/new）的具体受控错误原因 */
export function extractSideDiagnosticMessage(
  diff: DiffResponse,
  side: 'old' | 'new',
  sideMeta: ImageSideMetadata,
): string {
  if (typeof diff.contentText === 'string' && diff.contentText.trim().length > 0) {
    const segments = diff.contentText
      .split(';')
      .map((part) => part.trim())
      .filter((part) => part.length > 0);
    const prefix = `${side}:`;
    const matched = segments.find((seg) => seg.toLowerCase().startsWith(prefix));
    if (matched !== undefined) {
      const detail = matched.slice(prefix.length).trim();
      if (detail.length > 0) {
        return detail;
      }
    }
    if (segments.length > 0) {
      return diff.contentText.trim();
    }
  }

  if (diff.summaryOnly || diff.truncatedReasons.includes('MaxBytes')) {
    return `图片体积（${formatByteSize(sideMeta.byteSize)}）或像素尺寸超出安全预览上限，已受控禁用预览。`;
  }
  if (sideMeta.width <= 0 || sideMeta.height <= 0) {
    return '图片头部已损坏或无法解析尺寸，已安全禁用预览，不伪造文本 Patch。';
  }
  return '图片预览句柄不可用（可能已损坏、超限或被安全策略拦截），已安全禁用预览。';
}

/**
 * 将任意输入（ResolvePreviewResult 或受限字符串）统一转为实际字节并执行完整审计：
 * - 严禁直接放行裸 blob: URL 或不带原始字节的对象；
 * - 所有合法输入必须产出经审计的不可变字节副本及规范 MIME，供组件创建受控 Blob Object URL。
 */
export function extractAndAuditPreviewInput(
  raw: unknown,
  expectedFormat: string,
  expectedCtx?: Partial<ImagePreviewRequestContext>,
): ImagePreviewAuditResult {
  if (typeof raw === 'string') {
    const decoded = decodeSafeDataImageUriToPayload(raw, expectedFormat);
    if (!decoded.ok) {
      return {
        safe: false,
        failureKind: decoded.failureKind,
        reason: decoded.reason,
        violations: decoded.violations,
        canonicalMime: null,
        sanitizedBytes: null,
      };
    }
    return auditImagePreviewPayload(decoded.payload, expectedFormat, expectedCtx);
  }

  if (raw !== null && typeof raw === 'object') {
    const candidate = raw as Record<string, unknown>;
    if ('bytes' in candidate && candidate.bytes !== undefined) {
      const mimeType =
        typeof candidate.mimeType === 'string' ? candidate.mimeType : undefined;
      const contentType =
        typeof candidate.contentType === 'string' ? candidate.contentType : undefined;
      const metadata =
        candidate.metadata !== null &&
        candidate.metadata !== undefined &&
        typeof candidate.metadata === 'object'
          ? (candidate.metadata as ImagePreviewPayloadMetadata)
          : undefined;

      return auditImagePreviewPayload(
        {
          bytes: candidate.bytes as Uint8Array | ArrayBuffer,
          mimeType,
          contentType,
          metadata,
        },
        expectedFormat,
        expectedCtx,
      );
    }

    // 显式拦截缺失原始字节的旧式 { src: 'blob:...' } 或外部链接对象，绝不放行未审计 blob: 字符串
    if (typeof candidate.src === 'string') {
      const trimmedSrc = candidate.src.trim().toLowerCase();
      if (trimmedSrc.startsWith('blob:')) {
        return {
          safe: false,
          failureKind: 'blocked',
          reason:
            '禁止直接放行未经实际字节审计的 blob: 预览地址，必须由 resolvePreview 提供原始二进制字节',
          violations: ['unverified_blob_url'],
          canonicalMime: null,
          sanitizedBytes: null,
        };
      }
      return extractAndAuditPreviewInput(candidate.src, expectedFormat, expectedCtx);
    }
  }

  return {
    safe: false,
    failureKind: 'blocked',
    reason: '图片预览载荷格式非法或缺少原始二进制字节，已拦截渲染',
    violations: ['missing_preview_bytes'],
    canonicalMime: null,
    sanitizedBytes: null,
  };
}

/** 按句柄 / 侧名 / 指纹顺序从外部 previewSources 字典查找同步预览输入 */
export function lookupProvidedPreviewSource(
  previewSources: Readonly<Record<string, ImagePreviewSourceInput>> | undefined,
  side: 'old' | 'new',
  sideMeta: ImageSideMetadata,
): ImagePreviewSourceInput | null {
  if (previewSources === undefined) {
    return null;
  }
  const candidateKeys: string[] = [];
  if (sideMeta.previewHandle !== null && sideMeta.previewHandle.length > 0) {
    candidateKeys.push(sideMeta.previewHandle);
  }
  candidateKeys.push(side);
  if (sideMeta.fingerprint.length > 0) {
    candidateKeys.push(sideMeta.fingerprint);
  }

  for (const key of candidateKeys) {
    if (Object.prototype.hasOwnProperty.call(previewSources, key)) {
      const found = previewSources[key];
      if (found !== undefined) {
        return found;
      }
    }
  }
  return null;
}

/** 生成单侧完整请求身份键，用于复用判定与过期检测 */
export function makeSideIdentityKey(ctx: ImagePreviewRequestContext): string {
  return [
    ctx.repoId,
    ctx.repoPath,
    ctx.basis,
    String(ctx.stateVersion),
    String(ctx.indexVersion),
    ctx.side,
    ctx.fingerprint,
    ctx.previewHandle,
    ctx.format.toLowerCase(),
  ].join('|');
}

/** 构造缺侧初始状态 */
export function makeMissingSideState(side: 'old' | 'new'): ImagePreviewSideState {
  return {
    side,
    status: 'missing',
    metadata: null,
    src: null,
    errorMessage: null,
    securityViolations: [],
    previewHandle: null,
    fingerprint: null,
  };
}

/** 同步计算单侧可立即可判定的状态（仅用于 SSR 渲染首帧，所有输入同样强制通过字节级审计） */
export function evaluateSideSynchronously(
  side: 'old' | 'new',
  sideMeta: ImageSideMetadata | null,
  diff: DiffResponse,
  previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>,
): ImagePreviewSideState {
  if (sideMeta === null) {
    return makeMissingSideState(side);
  }

  if (!isSupportedImageFormat(sideMeta.format)) {
    return {
      side,
      status: 'error',
      metadata: sideMeta,
      src: null,
      errorMessage: `不支持的图片预览格式：${sideMeta.format}`,
      securityViolations: [],
      previewHandle: sideMeta.previewHandle,
      fingerprint: sideMeta.fingerprint,
    };
  }

  if (sideMeta.previewHandle === null || sideMeta.previewHandle.trim().length === 0) {
    return {
      side,
      status: 'error',
      metadata: sideMeta,
      src: null,
      errorMessage: extractSideDiagnosticMessage(diff, side, sideMeta),
      securityViolations: [],
      previewHandle: null,
      fingerprint: sideMeta.fingerprint,
    };
  }

  const provided = lookupProvidedPreviewSource(previewSources, side, sideMeta);
  if (provided !== null) {
    const reqCtx: ImagePreviewRequestContext = {
      repoId: diff.repoId,
      repoPath: diff.repoPath,
      basis: diff.basis,
      stateVersion: diff.stateVersion,
      indexVersion: diff.indexVersion,
      side,
      fingerprint: sideMeta.fingerprint,
      previewHandle: sideMeta.previewHandle,
      format: sideMeta.format,
    };
    const audit = extractAndAuditPreviewInput(provided, sideMeta.format, reqCtx);
    if (!audit.safe || audit.sanitizedBytes === null || audit.canonicalMime === null) {
      return {
        side,
        status: audit.failureKind ?? 'blocked',
        metadata: sideMeta,
        src: null,
        errorMessage: audit.reason,
        securityViolations: audit.violations,
        previewHandle: sideMeta.previewHandle,
        fingerprint: sideMeta.fingerprint,
      };
    }

    // 仅在无挂载生命周期的 SSR 回退态使用由审计字节重新编码的受控 data URI，客户端挂载后统一替换为 Blob Object URL
    const encoded = encodeBytesToBase64(audit.sanitizedBytes);
    return {
      side,
      status: 'ready',
      metadata: sideMeta,
      src: `data:${audit.canonicalMime};base64,${encoded}`,
      errorMessage: null,
      securityViolations: [],
      previewHandle: sideMeta.previewHandle,
      fingerprint: sideMeta.fingerprint,
    };
  }

  return {
    side,
    status: 'idle',
    metadata: sideMeta,
    src: null,
    errorMessage: null,
    securityViolations: [],
    previewHandle: sideMeta.previewHandle,
    fingerprint: sideMeta.fingerprint,
  };
}

/** 校验会话状态是否与当前 DiffResponse 完全对齐，避免切换瞬间闪现旧图 */
export function isSessionAlignedWithDiff(
  session: ImagePreviewSessionState,
  diff: DiffResponse,
): boolean {
  const ctx = session.activeContext;
  if (ctx === null) {
    return false;
  }
  const oldMeta = diff.imageDiff?.oldSide ?? null;
  const newMeta = diff.imageDiff?.newSide ?? null;
  return (
    ctx.repoId === diff.repoId &&
    ctx.repoPath === diff.repoPath &&
    ctx.basis === diff.basis &&
    ctx.stateVersion === diff.stateVersion &&
    ctx.indexVersion === diff.indexVersion &&
    ctx.sourceFingerprint === diff.sourceFingerprint &&
    session.oldSide.fingerprint === (oldMeta?.fingerprint ?? null) &&
    session.oldSide.previewHandle === (oldMeta?.previewHandle ?? null) &&
    session.newSide.fingerprint === (newMeta?.fingerprint ?? null) &&
    session.newSide.previewHandle === (newMeta?.previewHandle ?? null)
  );
}

export interface TrackedHandleLease {
  side: 'old' | 'new';
  handle: string;
  repoId: string;
  fullKey: string;
  released: boolean;
}

export interface TrackedObjectUrlEntry {
  url: string;
  fullKey: string;
  sourceRef: ImagePreviewSourceInput | null;
  revoked: boolean;
}
