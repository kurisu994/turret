// 布局 Store 响应式状态与作用域缓存容器

import type { CommandError, WindowKind } from '$lib/ipc';
import { createScopedLayoutDefault } from './sanitize';
import type { LayoutStoreState } from './state-model';
import type {
  LayoutPersistenceAdapter,
  LayoutStaleConflictInfo,
  VersionedLayoutSnapshot,
} from './types';

export interface CreateLayoutStoreStateParams {
  adapter: LayoutPersistenceAdapter;
  writerId: string;
  windowKind: WindowKind;
  viewportWidth: number;
  hasExplicitViewportWidth: boolean;
  debounceMs: number;
}

/** 创建布局 Store 的全部响应式字段、普通状态与隔离缓存表 */
export function createLayoutStoreState(
  params: CreateLayoutStoreStateParams,
): LayoutStoreState {
  let activeRepoId = $state<string | null>(null);
  let windowKind = $state<WindowKind>(params.windowKind);
  let selectionEpoch = $state<number>(0);
  let viewportWidth = $state<number>(params.viewportWidth);
  let hasExplicitViewportWidth = params.hasExplicitViewportWidth;
  let layout = $state<VersionedLayoutSnapshot>(
    createScopedLayoutDefault(null, params.windowKind),
  );
  let loadGeneration = $state<number>(0);
  let saveSequence = $state<number>(0);
  let isLoading = $state<boolean>(false);
  let isSaving = $state<boolean>(false);
  let isDirty = $state<boolean>(false);
  let lastError = $state<CommandError | null>(null);
  let staleConflict = $state<LayoutStaleConflictInfo | null>(null);

  return {
    get activeRepoId() {
      return activeRepoId;
    },
    set activeRepoId(value) {
      activeRepoId = value;
    },
    get windowKind() {
      return windowKind;
    },
    set windowKind(value) {
      windowKind = value;
    },
    get selectionEpoch() {
      return selectionEpoch;
    },
    set selectionEpoch(value) {
      selectionEpoch = value;
    },
    get viewportWidth() {
      return viewportWidth;
    },
    set viewportWidth(value) {
      viewportWidth = value;
    },
    get hasExplicitViewportWidth() {
      return hasExplicitViewportWidth;
    },
    set hasExplicitViewportWidth(value) {
      hasExplicitViewportWidth = value;
    },
    get layout() {
      return layout;
    },
    set layout(value) {
      layout = value;
    },
    get loadGeneration() {
      return loadGeneration;
    },
    set loadGeneration(value) {
      loadGeneration = value;
    },
    get saveSequence() {
      return saveSequence;
    },
    set saveSequence(value) {
      saveSequence = value;
    },
    get isLoading() {
      return isLoading;
    },
    set isLoading(value) {
      isLoading = value;
    },
    get isSaving() {
      return isSaving;
    },
    set isSaving(value) {
      isSaving = value;
    },
    get isDirty() {
      return isDirty;
    },
    set isDirty(value) {
      isDirty = value;
    },
    get lastError() {
      return lastError;
    },
    set lastError(value) {
      lastError = value;
    },
    get staleConflict() {
      return staleConflict;
    },
    set staleConflict(value) {
      staleConflict = value;
    },
    storeEpoch: 0,
    adapter: params.adapter,
    writerId: params.writerId,
    debounceMs: params.debounceMs,
    layoutCache: new Map<string, VersionedLayoutSnapshot>(),
    localRevisionByKey: new Map<string, number>(),
    committedRevisionByKey: new Map<string, number>(),
    dirtyKeys: new Set<string>(),
    writeSequenceByKey: new Map<string, number>(),
    loadedWriteEpochByKey: new Map<string, number>(),
    loadedWriterIdByKey: new Map<string, string | null>(),
    confirmedWriteEpochByKey: new Map<string, number>(),
    confirmedWriteSequenceByKey: new Map<string, number>(),
    confirmedWriterIdByKey: new Map<string, string | null>(),
    activeWriteEpochByKey: new Map<string, number>(),
    staleConflictByKey: new Map<string, LayoutStaleConflictInfo>(),
    pendingTimersByKey: new Map<string, ReturnType<typeof setTimeout>>(),
    pendingPayloadByKey: new Map<
      string,
      { layout: VersionedLayoutSnapshot; revision: number; selectionEpoch: number }
    >(),
    queuedSaveByKey: new Map<
      string,
      { layout: VersionedLayoutSnapshot; revision: number }
    >(),
    inFlightPromiseByKey: new Map<string, Promise<void>>(),
    inFlightRevisionByKey: new Map<string, number>(),
    inFlightSaves: new Set<Promise<void>>(),
  };
}
