// Diff 图片预览句柄单一释放所有权追踪与受控模式去重释放协调器（P1-03）
import type { DiffResponse } from '$lib/ipc';
import type { ImagePreviewReleaser } from './imagePreviewModel';
import {
  defaultDiffReleasePreview,
  extractDiffPreviewHandles,
} from './diffViewerModel';

interface OwnedPreviewHandleRecord {
  handle: string;
  repoId: string;
  handedOff: boolean;
}

/** 控制器级图片预览句柄所有权追踪器接口 */
export interface DiffPreviewHandleTracker {
  /** 经去重集合保护后单次释放指定图片预览句柄，杜绝同一句柄重复释放 */
  releasePreviewHandle(previewHandle: string, ctx?: { repoId?: string }): Promise<void>;
  /** 登记被接纳为 activeDiff 的响应句柄，默认归本控制器持有（未移交） */
  trackAcceptedDiffHandles(nextDiff: DiffResponse): void;
  /** 释放迟到/失配/校验失败/卸载后到达的被拒收响应所携带的双侧图片句柄 */
  releaseRejectedDiffHandles(
    rejectedDiff: DiffResponse,
    activeDiff: DiffResponse | null,
  ): void;
  /** 切文件、切基准或新响应替换旧响应时，释放旧响应中尚未移交外部 imageSlot 的句柄 */
  releaseReplacedDiffHandles(
    prevDiff: DiffResponse | null,
    nextDiff: DiffResponse | null,
  ): void;
  /** 标记指定 DiffResponse 的预览句柄已移交给外部 imageSlot 内 ImageDiff 独立管理释放 */
  markPreviewHandlesHandedOff(handedDiff: DiffResponse): void;
  /** 卸载时释放所有本控制器仍持有且未移交给外部 imageSlot 的句柄 */
  releaseAllUnclaimedHandles(activeDiff: DiffResponse | null): void;
  /** 返回已显式去重释放的句柄只读副本 */
  getReleasedPreviewHandles(): string[];
}

/**
 * 创建 Diff 图片预览句柄单一释放所有权追踪器：
 * 防止迟到响应、被替换响应或卸载时句柄泄漏，同时确保同一句柄绝不被重复释放。
 */
export function createDiffPreviewHandleTracker(
  releasePreviewFn: ImagePreviewReleaser = defaultDiffReleasePreview,
): DiffPreviewHandleTracker {
  const ownedPreviewHandles = new Map<string, OwnedPreviewHandleRecord>();
  const releasedPreviewHandleSet = new Set<string>();
  const releasedPreviewHandles: string[] = [];

  async function releasePreviewHandle(
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> {
    if (typeof previewHandle !== 'string') {
      return;
    }
    const normalized = previewHandle.trim();
    if (normalized.length === 0) {
      return;
    }
    if (releasedPreviewHandleSet.has(normalized)) {
      ownedPreviewHandles.delete(normalized);
      return;
    }
    releasedPreviewHandleSet.add(normalized);
    const existing = ownedPreviewHandles.get(normalized);
    ownedPreviewHandles.delete(normalized);
    releasedPreviewHandles.push(normalized);
    const repoId = ctx?.repoId ?? existing?.repoId;
    try {
      await releasePreviewFn(normalized, repoId !== undefined ? { repoId } : undefined);
    } catch {
      // 句柄释放回调异常不阻断主流程
    }
  }

  function trackAcceptedDiffHandles(nextDiff: DiffResponse): void {
    const handles = extractDiffPreviewHandles(nextDiff);
    for (const handle of handles) {
      if (releasedPreviewHandleSet.has(handle)) {
        continue;
      }
      if (!ownedPreviewHandles.has(handle)) {
        ownedPreviewHandles.set(handle, {
          handle,
          repoId: nextDiff.repoId,
          handedOff: false,
        });
      }
    }
  }

  function releaseRejectedDiffHandles(
    rejectedDiff: DiffResponse,
    activeDiff: DiffResponse | null,
  ): void {
    const activeKeepSet = new Set<string>(extractDiffPreviewHandles(activeDiff));
    const handles = extractDiffPreviewHandles(rejectedDiff);
    for (const handle of handles) {
      if (activeKeepSet.has(handle)) {
        continue;
      }
      void releasePreviewHandle(handle, { repoId: rejectedDiff.repoId });
    }
  }

  function releaseReplacedDiffHandles(
    prevDiff: DiffResponse | null,
    nextDiff: DiffResponse | null,
  ): void {
    if (prevDiff === null) {
      return;
    }
    const nextKeepSet = new Set<string>(extractDiffPreviewHandles(nextDiff));
    const prevHandles = extractDiffPreviewHandles(prevDiff);
    for (const handle of prevHandles) {
      if (nextKeepSet.has(handle)) {
        continue;
      }
      const record = ownedPreviewHandles.get(handle);
      if (record !== undefined && record.handedOff) {
        ownedPreviewHandles.delete(handle);
        continue;
      }
      void releasePreviewHandle(handle, { repoId: prevDiff.repoId });
    }
  }

  function markPreviewHandlesHandedOff(handedDiff: DiffResponse): void {
    const handles = extractDiffPreviewHandles(handedDiff);
    for (const handle of handles) {
      const existing = ownedPreviewHandles.get(handle);
      if (existing !== undefined) {
        existing.handedOff = true;
      } else if (!releasedPreviewHandleSet.has(handle)) {
        ownedPreviewHandles.set(handle, {
          handle,
          repoId: handedDiff.repoId,
          handedOff: true,
        });
      }
    }
  }

  function releaseAllUnclaimedHandles(activeDiff: DiffResponse | null): void {
    const snapshotEntries = [...ownedPreviewHandles.values()];
    ownedPreviewHandles.clear();
    const handedOffSet = new Set<string>();
    for (const entry of snapshotEntries) {
      if (entry.handedOff) {
        handedOffSet.add(entry.handle);
        continue;
      }
      void releasePreviewHandle(entry.handle, { repoId: entry.repoId });
    }
    if (activeDiff !== null) {
      for (const handle of extractDiffPreviewHandles(activeDiff)) {
        if (!handedOffSet.has(handle)) {
          void releasePreviewHandle(handle, { repoId: activeDiff.repoId });
        }
      }
    }
  }

  function getReleasedPreviewHandles(): string[] {
    return [...releasedPreviewHandles];
  }

  return {
    releasePreviewHandle,
    trackAcceptedDiffHandles,
    releaseRejectedDiffHandles,
    releaseReplacedDiffHandles,
    markPreviewHandlesHandedOff,
    releaseAllUnclaimedHandles,
    getReleasedPreviewHandles,
  };
}

/** 受控 diff 模式（无控制器）下的图片预览句柄去重协调器接口 */
export interface ControlledPreviewHandleCoordinator {
  /** 单次去重释放句柄，避免与内置 ImageDiff 重复触发 media.release */
  releaseOnce(previewHandle: string, ctx?: { repoId?: string }): Promise<void>;
  /** 在受控 diff 句柄键切换或组件卸载时，释放不再保留的旧句柄 */
  releaseOnKeyCleanup(params: {
    prevKey: string;
    nextKey: string;
    repoId: string | undefined;
    handedToCustomSlot: boolean;
  }): void;
}

/**
 * 创建受控 diff 模式下的句柄去重释放协调器（供 DiffViewer 无控制器纯展示模式复用）。
 */
export function createControlledPreviewHandleCoordinator(
  getReleaser: () => ImagePreviewReleaser | undefined,
): ControlledPreviewHandleCoordinator {
  const releasedHandles = new Set<string>();

  async function releaseOnce(
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> {
    if (typeof previewHandle !== 'string') {
      return;
    }
    const normalized = previewHandle.trim();
    if (normalized.length === 0 || releasedHandles.has(normalized)) {
      return;
    }
    releasedHandles.add(normalized);
    const currentReleaser = getReleaser();
    await (currentReleaser ?? defaultDiffReleasePreview)(normalized, ctx);
  }

  function releaseOnKeyCleanup(params: {
    prevKey: string;
    nextKey: string;
    repoId: string | undefined;
    handedToCustomSlot: boolean;
  }): void {
    if (params.handedToCustomSlot || params.prevKey.length === 0) {
      return;
    }
    const handles = params.prevKey.split('|').filter((h) => h.length > 0);
    // nextKey === prevKey 仅发生在组件卸载时（释放全部）；否则为句柄切换（仅释放不再保留的旧句柄）
    const keepSet =
      params.nextKey === params.prevKey
        ? new Set<string>()
        : new Set<string>(params.nextKey.split('|').filter((h) => h.length > 0));
    for (const handle of handles) {
      if (!keepSet.has(handle)) {
        void releaseOnce(
          handle,
          params.repoId !== undefined ? { repoId: params.repoId } : undefined,
        );
      }
    }
  }

  return {
    releaseOnce,
    releaseOnKeyCleanup,
  };
}
