import { normalizeCommandError } from '$lib/ipc';
import type { DiffResponse, ImageSideMetadata } from '$lib/ipc';
import { defaultReleaseImagePreview } from './imagePreviewModel';
import type {
  ImagePreviewRequestContext,
  ImagePreviewSourceInput,
  ImagePreviewReleaser,
  ImagePreviewStaleDropReason,
  ImagePreviewSideState,
  ImagePreviewSessionContext,
  ImagePreviewSessionState,
  ImagePreviewSessionManagerOptions,
  ImagePreviewSessionManager,
} from './imagePreviewModel';
import { toStandaloneArrayBuffer, isSupportedImageFormat } from './imagePreviewEncoding';
import {
  defaultCreateObjectUrl,
  defaultRevokeObjectUrl,
  extractSideDiagnosticMessage,
  extractAndAuditPreviewInput,
  lookupProvidedPreviewSource,
  makeSideIdentityKey,
  makeMissingSideState,
} from './imagePreviewSessionSupport';
import type { TrackedHandleLease, TrackedObjectUrlEntry } from './imagePreviewSessionSupport';

/**
 * 创建可独立单测的图片预览会话生命周期管理器：
 * - 严禁直接放行未经实际字节审计的裸 blob: URL；所有渲染给 `<img>` 的预览地址均由本管理器
 *   在完成字节级格式/SVG 安全审计后通过 `URL.createObjectURL(new Blob(...))` 统一签发；
 * - 切换文件、切换 Staged/Unstaged 基准、版本升版、解码失败或组件卸载时，立即释放旧 previewHandle 并 revokeObjectURL；
 * - 异步解析返回时严格校验 repoId / repoPath / basis / stateVersion / indexVersion / fingerprint / previewHandle，
 *   拒收一切迟到响应且不为其创建多余 Object URL。
 */
export function createImagePreviewSessionManager(
  options: ImagePreviewSessionManagerOptions = {},
): ImagePreviewSessionManager {
  const resolvePreview = options.resolvePreview;
  const releasePreview: ImagePreviewReleaser =
    options.releasePreview ?? defaultReleaseImagePreview;
  const createObjectUrl = options.createObjectUrl ?? defaultCreateObjectUrl;
  const revokeObjectUrl = options.revokeObjectUrl ?? defaultRevokeObjectUrl;

  let activeContext: ImagePreviewSessionContext | null = null;
  let oldSide: ImagePreviewSideState = makeMissingSideState('old');
  let newSide: ImagePreviewSideState = makeMissingSideState('new');
  let generation = 0;
  let droppedStaleCount = 0;
  let lastDroppedReason: ImagePreviewStaleDropReason | null = null;
  let disposed = false;

  const activeLeases = new Map<'old' | 'new', TrackedHandleLease>();
  const activeObjectUrls = new Map<'old' | 'new', TrackedObjectUrlEntry>();
  const releasedHandles: string[] = [];
  const revokedObjectUrls: string[] = [];
  const listeners = new Set<(state: ImagePreviewSessionState) => void>();

  function snapshotState(): ImagePreviewSessionState {
    return {
      activeContext: activeContext ? { ...activeContext } : null,
      oldSide: {
        ...oldSide,
        securityViolations: [...oldSide.securityViolations],
      },
      newSide: {
        ...newSide,
        securityViolations: [...newSide.securityViolations],
      },
      generation,
      activeHandles: [...activeLeases.values()]
        .filter((lease) => !lease.released)
        .map((lease) => lease.handle),
      releasedHandles: [...releasedHandles],
      revokedObjectUrls: [...revokedObjectUrls],
      droppedStaleCount,
      lastDroppedReason,
      disposed,
    };
  }

  function emitChange(): void {
    const snap = snapshotState();
    for (const listener of listeners) {
      listener(snap);
    }
  }

  function safeRevokeUrl(url: string): void {
    if (url.length === 0) {
      return;
    }
    revokedObjectUrls.push(url);
    try {
      revokeObjectUrl(url);
    } catch {
      // 清理阶段安全忽略回收回调异常
    }
  }

  async function safeReleaseLease(lease: TrackedHandleLease): Promise<void> {
    if (lease.released) {
      return;
    }
    lease.released = true;
    releasedHandles.push(lease.handle);
    try {
      await releasePreview(lease.handle, { repoId: lease.repoId });
    } catch {
      // 释放失败不中断主清理流程
    }
  }

  function revokeSideObjectUrl(side: 'old' | 'new'): void {
    const existing = activeObjectUrls.get(side);
    if (existing !== undefined) {
      activeObjectUrls.delete(side);
      if (!existing.revoked) {
        existing.revoked = true;
        safeRevokeUrl(existing.url);
      }
    }
  }

  function releaseSideLease(side: 'old' | 'new'): Promise<void> {
    const existing = activeLeases.get(side);
    if (existing !== undefined) {
      activeLeases.delete(side);
      return safeReleaseLease(existing);
    }
    return Promise.resolve();
  }

  function setSideState(side: 'old' | 'new', next: ImagePreviewSideState): void {
    if (side === 'old') {
      oldSide = next;
    } else {
      newSide = next;
    }
  }

  function getSideState(side: 'old' | 'new'): ImagePreviewSideState {
    return side === 'old' ? oldSide : newSide;
  }

  /** 基于通过安全审计的原始字节签发受控 Object URL */
  function createAuditedBlobUrl(sanitizedBytes: Uint8Array, canonicalMime: string): string {
    const blob = new Blob([toStandaloneArrayBuffer(sanitizedBytes)], {
      type: canonicalMime,
    });
    const url = createObjectUrl(blob);
    if (typeof url !== 'string' || !url.trim().toLowerCase().startsWith('blob:')) {
      if (typeof url === 'string' && url.length > 0) {
        safeRevokeUrl(url);
      }
      throw new Error('URL.createObjectURL 返回了非法的预览地址');
    }
    return url;
  }

  /** 判定异步返回时是否已过期，并返回精准的失配原因 */
  function detectStaleReason(
    reqCtx: ImagePreviewRequestContext,
    capturedGeneration: number,
  ): ImagePreviewStaleDropReason | null {
    if (disposed) {
      return 'disposed';
    }
    if (activeContext === null) {
      return 'missing_session';
    }
    if (activeContext.repoId !== reqCtx.repoId) {
      return 'repo_mismatch';
    }
    if (activeContext.repoPath !== reqCtx.repoPath) {
      return 'path_mismatch';
    }
    if (activeContext.basis !== reqCtx.basis) {
      return 'basis_mismatch';
    }
    if (activeContext.stateVersion !== reqCtx.stateVersion) {
      return 'stale_state_version';
    }
    if (activeContext.indexVersion !== reqCtx.indexVersion) {
      return 'stale_index_version';
    }
    const currentSide = getSideState(reqCtx.side);
    if (currentSide.fingerprint !== reqCtx.fingerprint) {
      return 'fingerprint_mismatch';
    }
    if (currentSide.previewHandle !== reqCtx.previewHandle) {
      return 'handle_mismatch';
    }
    if (capturedGeneration !== generation) {
      return 'generation_mismatch';
    }
    return null;
  }

  async function releaseAll(): Promise<void> {
    generation += 1;
    activeContext = null;
    const releaseTasks: Promise<void>[] = [
      releaseSideLease('old'),
      releaseSideLease('new'),
    ];
    revokeSideObjectUrl('old');
    revokeSideObjectUrl('new');
    oldSide = makeMissingSideState('old');
    newSide = makeMissingSideState('new');
    emitChange();
    await Promise.allSettled(releaseTasks);
  }

  async function sync(
    diff: DiffResponse | null,
    previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>,
  ): Promise<void> {
    if (disposed) {
      return;
    }

    if (diff === null || diff.kind !== 'Image') {
      await releaseAll();
      return;
    }

    const nextContext: ImagePreviewSessionContext = {
      repoId: diff.repoId,
      repoPath: diff.repoPath,
      basis: diff.basis,
      stateVersion: diff.stateVersion,
      indexVersion: diff.indexVersion,
      sourceFingerprint: diff.sourceFingerprint,
    };

    const contextChanged =
      activeContext === null ||
      activeContext.repoId !== nextContext.repoId ||
      activeContext.repoPath !== nextContext.repoPath ||
      activeContext.basis !== nextContext.basis ||
      activeContext.stateVersion !== nextContext.stateVersion ||
      activeContext.indexVersion !== nextContext.indexVersion ||
      activeContext.sourceFingerprint !== nextContext.sourceFingerprint;

    const sidesToSync: Array<{ side: 'old' | 'new'; meta: ImageSideMetadata | null }> = [
      { side: 'old', meta: diff.imageDiff?.oldSide ?? null },
      { side: 'new', meta: diff.imageDiff?.newSide ?? null },
    ];

    let anySideIdentityChanged = contextChanged;
    for (const item of sidesToSync) {
      const prevSide = getSideState(item.side);
      if (
        prevSide.fingerprint !== (item.meta?.fingerprint ?? null) ||
        prevSide.previewHandle !== (item.meta?.previewHandle ?? null) ||
        (prevSide.metadata?.format ?? null) !== (item.meta?.format ?? null)
      ) {
        anySideIdentityChanged = true;
        break;
      }
    }

    if (anySideIdentityChanged) {
      generation += 1;
    }
    const capturedGeneration = generation;
    activeContext = nextContext;

    const releaseTasks: Promise<void>[] = [];
    const resolveTasks: Promise<void>[] = [];

    for (const { side, meta } of sidesToSync) {
      if (meta === null) {
        releaseTasks.push(releaseSideLease(side));
        revokeSideObjectUrl(side);
        setSideState(side, makeMissingSideState(side));
        continue;
      }

      if (!isSupportedImageFormat(meta.format)) {
        releaseTasks.push(releaseSideLease(side));
        revokeSideObjectUrl(side);
        setSideState(side, {
          side,
          status: 'error',
          metadata: meta,
          src: null,
          errorMessage: `不支持的图片预览格式：${meta.format}`,
          securityViolations: [],
          previewHandle: meta.previewHandle,
          fingerprint: meta.fingerprint,
        });
        continue;
      }

      if (meta.previewHandle === null || meta.previewHandle.trim().length === 0) {
        releaseTasks.push(releaseSideLease(side));
        revokeSideObjectUrl(side);
        setSideState(side, {
          side,
          status: 'error',
          metadata: meta,
          src: null,
          errorMessage: extractSideDiagnosticMessage(diff, side, meta),
          securityViolations: [],
          previewHandle: null,
          fingerprint: meta.fingerprint,
        });
        continue;
      }

      const reqCtx: ImagePreviewRequestContext = {
        repoId: diff.repoId,
        repoPath: diff.repoPath,
        basis: diff.basis,
        stateVersion: diff.stateVersion,
        indexVersion: diff.indexVersion,
        side,
        fingerprint: meta.fingerprint,
        previewHandle: meta.previewHandle,
        format: meta.format,
      };
      const fullKey = makeSideIdentityKey(reqCtx);
      const existingLease = activeLeases.get(side);

      // 若该侧已有不同身份的旧句柄，立刻释放旧句柄并回收旧 Object URL
      if (existingLease !== undefined && existingLease.fullKey !== fullKey) {
        releaseTasks.push(releaseSideLease(side));
        revokeSideObjectUrl(side);
      }

      const lease: TrackedHandleLease =
        existingLease !== undefined && existingLease.fullKey === fullKey && !existingLease.released
          ? existingLease
          : {
              side,
              handle: meta.previewHandle,
              repoId: diff.repoId,
              fullKey,
              released: false,
            };
      activeLeases.set(side, lease);

      // 1. 优先消费外部同步注入的 previewSources（同样严格走字节审计 + 组件内 createObjectURL）
      const provided = lookupProvidedPreviewSource(previewSources, side, meta);
      if (provided !== null) {
        const existingUrl = activeObjectUrls.get(side);
        const currentSide = getSideState(side);
        if (
          !anySideIdentityChanged &&
          existingUrl !== undefined &&
          !existingUrl.revoked &&
          existingUrl.fullKey === fullKey &&
          existingUrl.sourceRef === provided &&
          currentSide.status === 'ready'
        ) {
          continue;
        }

        revokeSideObjectUrl(side);
        const audit = extractAndAuditPreviewInput(provided, meta.format, reqCtx);
        if (!audit.safe || audit.sanitizedBytes === null || audit.canonicalMime === null) {
          setSideState(side, {
            side,
            status: audit.failureKind ?? 'blocked',
            metadata: meta,
            src: null,
            errorMessage: audit.reason,
            securityViolations: audit.violations,
            previewHandle: meta.previewHandle,
            fingerprint: meta.fingerprint,
          });
          continue;
        }

        try {
          const objectUrl = createAuditedBlobUrl(audit.sanitizedBytes, audit.canonicalMime);
          activeObjectUrls.set(side, {
            url: objectUrl,
            fullKey,
            sourceRef: provided,
            revoked: false,
          });
          setSideState(side, {
            side,
            status: 'ready',
            metadata: meta,
            src: objectUrl,
            errorMessage: null,
            securityViolations: [],
            previewHandle: meta.previewHandle,
            fingerprint: meta.fingerprint,
          });
        } catch (err) {
          const normalized = normalizeCommandError(err);
          setSideState(side, {
            side,
            status: 'error',
            metadata: meta,
            src: null,
            errorMessage: `[${normalized.code}] ${normalized.message}`,
            securityViolations: [],
            previewHandle: meta.previewHandle,
            fingerprint: meta.fingerprint,
          });
        }
        continue;
      }

      // 同身份且已就绪或加载中时幂等复用，避免重复触发解析
      const currentSide = getSideState(side);
      if (
        !anySideIdentityChanged &&
        existingLease !== undefined &&
        existingLease.fullKey === fullKey &&
        (currentSide.status === 'ready' ||
          currentSide.status === 'loading' ||
          currentSide.status === 'blocked')
      ) {
        continue;
      }

      // 2. 存在异步 resolvePreview 时，拉取实际字节并严格审计后再创建受控 Blob Object URL
      if (resolvePreview !== undefined) {
        revokeSideObjectUrl(side);
        setSideState(side, {
          side,
          status: 'loading',
          metadata: meta,
          src: null,
          errorMessage: null,
          securityViolations: [],
          previewHandle: meta.previewHandle,
          fingerprint: meta.fingerprint,
        });

        const task = (async (): Promise<void> => {
          try {
            const rawResult = await resolvePreview(reqCtx);
            const staleReason = detectStaleReason(reqCtx, capturedGeneration);

            if (staleReason !== null) {
              droppedStaleCount += 1;
              lastDroppedReason = staleReason;
              await safeReleaseLease(lease);
              emitChange();
              return;
            }

            if (rawResult === null) {
              setSideState(side, {
                side,
                status: 'error',
                metadata: meta,
                src: null,
                errorMessage: '未能获取图片预览数据，已安全降级为错误态。',
                securityViolations: [],
                previewHandle: meta.previewHandle,
                fingerprint: meta.fingerprint,
              });
              emitChange();
              return;
            }

            const audit = extractAndAuditPreviewInput(rawResult, meta.format, reqCtx);
            if (!audit.safe || audit.sanitizedBytes === null || audit.canonicalMime === null) {
              setSideState(side, {
                side,
                status: audit.failureKind ?? 'blocked',
                metadata: meta,
                src: null,
                errorMessage: audit.reason,
                securityViolations: audit.violations,
                previewHandle: meta.previewHandle,
                fingerprint: meta.fingerprint,
              });
              emitChange();
              return;
            }

            const objectUrl = createAuditedBlobUrl(audit.sanitizedBytes, audit.canonicalMime);
            const postCreateStale = detectStaleReason(reqCtx, capturedGeneration);
            if (postCreateStale !== null) {
              safeRevokeUrl(objectUrl);
              droppedStaleCount += 1;
              lastDroppedReason = postCreateStale;
              await safeReleaseLease(lease);
              emitChange();
              return;
            }

            revokeSideObjectUrl(side);
            activeObjectUrls.set(side, {
              url: objectUrl,
              fullKey,
              sourceRef: null,
              revoked: false,
            });

            setSideState(side, {
              side,
              status: 'ready',
              metadata: meta,
              src: objectUrl,
              errorMessage: null,
              securityViolations: [],
              previewHandle: meta.previewHandle,
              fingerprint: meta.fingerprint,
            });
            emitChange();
          } catch (err) {
            const staleReason = detectStaleReason(reqCtx, capturedGeneration);
            if (staleReason !== null) {
              droppedStaleCount += 1;
              lastDroppedReason = staleReason;
              await safeReleaseLease(lease);
              emitChange();
              return;
            }
            const normalized = normalizeCommandError(err);
            setSideState(side, {
              side,
              status: 'error',
              metadata: meta,
              src: null,
              errorMessage: `[${normalized.code}] ${normalized.message}`,
              securityViolations: [],
              previewHandle: meta.previewHandle,
              fingerprint: meta.fingerprint,
            });
            emitChange();
          }
        })();

        resolveTasks.push(task);
        continue;
      }

      // 3. 既未传入 previewSources 也未注入 resolvePreview：安全保持待加载占位态
      revokeSideObjectUrl(side);
      setSideState(side, {
        side,
        status: 'idle',
        metadata: meta,
        src: null,
        errorMessage: null,
        securityViolations: [],
        previewHandle: meta.previewHandle,
        fingerprint: meta.fingerprint,
      });
    }

    emitChange();
    await Promise.allSettled([...releaseTasks, ...resolveTasks]);
  }

  function markImageLoadError(
    side: 'old' | 'new',
    previewHandle: string | null,
    reason?: string,
  ): void {
    if (disposed) {
      return;
    }
    const current = getSideState(side);
    if (current.previewHandle !== previewHandle || current.metadata === null) {
      return;
    }
    revokeSideObjectUrl(side);
    setSideState(side, {
      ...current,
      status: 'error',
      src: null,
      errorMessage: reason ?? '图片解码或渲染失败，请检查文件是否损坏。',
    });
    emitChange();
  }

  function subscribe(listener: (state: ImagePreviewSessionState) => void): () => void {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  async function dispose(): Promise<void> {
    if (disposed) {
      return;
    }
    disposed = true;
    await releaseAll();
    listeners.clear();
  }

  return {
    getState: snapshotState,
    subscribe,
    sync,
    markImageLoadError,
    releaseAll,
    dispose,
  };
}
