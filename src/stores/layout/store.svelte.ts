// 响应式布局 Store 组合层（汇总持久化、作用域加载与视图变更能力）

import {
  DEFAULT_MAIN_LAYOUT,
  resolveLayoutColumnWidths,
  type LayoutColumnWidths,
  type WindowKind,
} from '$lib/ipc';
import { createDefaultLayoutPersistenceAdapter } from './adapter';
import {
  generateLayoutWriterId,
  isFiniteNumber,
  isNonEmptyString,
  isPositiveFiniteNumber,
  isValidWindowKind,
  roundLogicalPx,
} from './primitives';
import { createScopedLayoutDefault } from './sanitize';
import { createLayoutStoreState } from './store-state.svelte';
import * as persistence from './store-persistence';
import * as scope from './store-scope';
import * as view from './store-view';
import type { LayoutStoreState } from './state-model';
import type {
  ClampWindowOptions,
  DisplayRect,
  LayoutPersistenceAdapter,
  LayoutStoreOptions,
  VersionedLayoutSnapshot,
  VerticalSplitterKind,
  WindowBoundsUpdate,
} from './types';

/** 创建基于 Svelte 5 Runes 的布局状态 Store 实例 */
export function createLayoutStore(options?: LayoutStoreOptions) {
  const adapter: LayoutPersistenceAdapter =
    options?.adapter ?? createDefaultLayoutPersistenceAdapter();
  const resolvedWriterId: string = isNonEmptyString(options?.writerId)
    ? options.writerId.trim()
    : generateLayoutWriterId();
  const initialWindowKind: WindowKind = isValidWindowKind(options?.windowKind)
    ? options.windowKind
    : 'main';
  const hasInitialViewportOverride = isPositiveFiniteNumber(
    options?.initialViewportWidth,
  );
  const initialViewportWidth: number = hasInitialViewportOverride
    ? roundLogicalPx(options!.initialViewportWidth!)
    : DEFAULT_MAIN_LAYOUT.width;
  const debounceMs: number =
    isFiniteNumber(options?.debounceMs) && options.debounceMs > 0
      ? Math.round(options.debounceMs)
      : 0;

  const state: LayoutStoreState = createLayoutStoreState({
    adapter,
    writerId: resolvedWriterId,
    windowKind: initialWindowKind,
    viewportWidth: initialViewportWidth,
    hasExplicitViewportWidth: hasInitialViewportOverride,
    debounceMs,
  });

  const columnWidths = $derived<LayoutColumnWidths>(
    resolveLayoutColumnWidths(state.layout, state.viewportWidth),
  );
  const isWritePaused = $derived<boolean>(state.staleConflict !== null);

  /** 更新当前视口逻辑宽度（仅接受有限正数，用于实时列宽与无失真保存参考） */
  function setViewportWidth(width: number): void {
    if (!isPositiveFiniteNumber(width)) {
      return;
    }
    state.viewportWidth = roundLogicalPx(width);
    state.hasExplicitViewportWidth = true;
  }

function reset(): void {
  state.storeEpoch += 1;
  state.loadGeneration += 1;
  state.saveSequence += 1;

  for (const timer of state.pendingTimersByKey.values()) {
    clearTimeout(timer);
  }
  state.pendingTimersByKey.clear();
  state.pendingPayloadByKey.clear();
  state.queuedSaveByKey.clear();
  state.inFlightPromiseByKey.clear();
  state.inFlightRevisionByKey.clear();
  state.layoutCache.clear();
  state.localRevisionByKey.clear();
  state.committedRevisionByKey.clear();
  state.dirtyKeys.clear();
  state.writeSequenceByKey.clear();
  state.loadedWriteEpochByKey.clear();
  state.loadedWriterIdByKey.clear();
  state.confirmedWriteEpochByKey.clear();
  state.confirmedWriteSequenceByKey.clear();
  state.confirmedWriterIdByKey.clear();
  state.activeWriteEpochByKey.clear();
  state.staleConflictByKey.clear();

  state.activeRepoId = null;
  state.windowKind = initialWindowKind;
  state.selectionEpoch = 0;
  state.viewportWidth = initialViewportWidth;
  state.hasExplicitViewportWidth = hasInitialViewportOverride;
  state.layout = createScopedLayoutDefault(null, initialWindowKind);
  state.isLoading = false;
  state.isSaving = false;
  state.isDirty = false;
  state.lastError = null;
  state.staleConflict = null;
}

  return {
    get writerId() {
      return state.writerId;
    },
    get layout() {
      return state.layout;
    },
    get activeRepoId() {
      return state.activeRepoId;
    },
    get windowKind() {
      return state.windowKind;
    },
    get selectionEpoch() {
      return state.selectionEpoch;
    },
    get viewportWidth() {
      return state.viewportWidth;
    },
    get columnWidths() {
      return columnWidths;
    },
    get loadGeneration() {
      return state.loadGeneration;
    },
    get saveSequence() {
      return state.saveSequence;
    },
    get isLoading() {
      return state.isLoading;
    },
    get isSaving() {
      return state.isSaving;
    },
    get isDirty() {
      return state.isDirty;
    },
    get lastError() {
      return state.lastError;
    },
    get staleConflict() {
      return state.staleConflict;
    },
    get isWritePaused() {
      return isWritePaused;
    },
    setViewportWidth,
    matchesScope: (repoId: string | null, epoch?: number) =>
      scope.matchesScope(state, repoId, epoch),
    bindRepoScope: (
      repoId: string | null,
      scopeOptions?: { windowKind?: WindowKind; selectionEpoch?: number },
    ) => scope.bindRepoScope(state, repoId, scopeOptions),
    reconcileRestoredViewport: (
      actualViewportWidth: number,
      restoredRatios?: {
        sidebarRatio?: number;
        middleRatio?: number;
        rightRatio?: number;
        workingCopyComposerRatio?: number;
      },
      scopeCheck?: { expectedRepoId?: string | null; expectedSelectionEpoch?: number },
    ) =>
      scope.reconcileRestoredViewport(
        state,
        actualViewportWidth,
        restoredRatios,
        scopeCheck,
      ),
    loadForRepo: (
      repoId: string | null,
      loadOptions?: {
        windowKind?: WindowKind;
        displays?: readonly DisplayRect[];
        sourceScaleFactor?: number;
        selectionEpoch?: number;
        forceReload?: boolean;
      },
    ) => scope.loadForRepo(state, repoId, loadOptions),
    setColumnRatios: (
      sidebarRatio: number,
      middleRatio: number,
      rightRatio: number,
      commitOptions?: { commit?: boolean },
    ) =>
      view.setColumnRatios(state, sidebarRatio, middleRatio, rightRatio, commitOptions),
    dragVerticalSplitter: (
      splitter: VerticalSplitterKind,
      deltaPx: number,
      viewportWidthOverride?: number,
    ) => view.dragVerticalSplitter(state, splitter, deltaPx, viewportWidthOverride),
    resetColumnRatios: (commitOptions?: { commit?: boolean }) =>
      view.resetColumnRatios(state, commitOptions),
    setWorkingCopyComposerRatio: (ratio: number, commitOptions?: { commit?: boolean }) =>
      view.setWorkingCopyComposerRatio(state, ratio, commitOptions),
    resetWorkingCopyComposerRatio: (commitOptions?: { commit?: boolean }) =>
      view.resetWorkingCopyComposerRatio(state, commitOptions),
    setWindowBounds: (
      bounds: WindowBoundsUpdate,
      boundsOptions?: {
        displays?: readonly DisplayRect[];
        sourceScaleFactor?: number;
        commit?: boolean;
      },
    ) => view.setWindowBounds(state, bounds, boundsOptions),
    applyDisplays: (
      displays: readonly DisplayRect[],
      displayOptions?: ClampWindowOptions & { commit?: boolean },
    ) => view.applyDisplays(state, displays, displayOptions),
    commitLayout: (commitOptions?: {
      expectedRepoId?: string | null;
      expectedWindowKind?: WindowKind;
      expectedSelectionEpoch?: number;
    }) => persistence.commitLayout(state, commitOptions),
    flush: () => persistence.flush(state),
    isScopeDirty: (repoId: string | null, windowKindOverride?: WindowKind) =>
      persistence.isScopeDirty(state, repoId, windowKindOverride),
    getStaleConflict: (repoId?: string | null, windowKindOverride?: WindowKind) =>
      persistence.getStaleConflict(state, repoId, windowKindOverride),
    isScopeWritePaused: (repoId?: string | null, windowKindOverride?: WindowKind) =>
      persistence.isScopeWritePaused(state, repoId, windowKindOverride),
    resolveStaleConflictByReload: (
      repoId?: string | null,
      reloadOptions?: {
        windowKind?: WindowKind;
        displays?: readonly DisplayRect[];
        sourceScaleFactor?: number;
      },
    ) => scope.resolveStaleConflictByReload(state, repoId, reloadOptions),
    clearStaleConflict: (repoId?: string | null, windowKindOverride?: WindowKind) =>
      persistence.clearStaleConflict(state, repoId, windowKindOverride),
    getConfirmedBaseline: (repoId?: string | null, windowKindOverride?: WindowKind) =>
      persistence.getConfirmedBaseline(state, repoId, windowKindOverride),
    getWriteSequence: (repoId?: string | null, windowKindOverride?: WindowKind) =>
      persistence.getWriteSequence(state, repoId, windowKindOverride),
    getWriteEpoch: (repoId?: string | null, windowKindOverride?: WindowKind) =>
      persistence.getWriteEpoch(state, repoId, windowKindOverride),
    getCachedLayout: (
      repoId: string | null,
      windowKindOverride?: WindowKind,
    ): VersionedLayoutSnapshot | null =>
      persistence.getCachedLayout(state, repoId, windowKindOverride),
    reset,
  };
}

export type LayoutStore = ReturnType<typeof createLayoutStore>;

/** 全局布局状态 Store 单例 */
export const layoutStore: LayoutStore = createLayoutStore();
