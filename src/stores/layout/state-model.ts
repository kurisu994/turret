// 布局 Store 内部共享状态模型与作用域键辅助

import type { CommandError, WindowKind } from '$lib/ipc';
import { makeLayoutScopeKey } from './primitives';
import type {
  LayoutPersistenceAdapter,
  LayoutStaleConflictInfo,
  VersionedLayoutSnapshot,
} from './types';

export interface LayoutPendingPayload {
  layout: VersionedLayoutSnapshot;
  revision: number;
  selectionEpoch: number;
}

export interface LayoutQueuedSave {
  layout: VersionedLayoutSnapshot;
  revision: number;
}

export interface LayoutStoreState {
  activeRepoId: string | null;
  windowKind: WindowKind;
  selectionEpoch: number;
  viewportWidth: number;
  hasExplicitViewportWidth: boolean;
  layout: VersionedLayoutSnapshot;
  loadGeneration: number;
  saveSequence: number;
  isLoading: boolean;
  isSaving: boolean;
  isDirty: boolean;
  lastError: CommandError | null;
  staleConflict: LayoutStaleConflictInfo | null;
  storeEpoch: number;
  adapter: LayoutPersistenceAdapter;
  writerId: string;
  debounceMs: number;
  layoutCache: Map<string, VersionedLayoutSnapshot>;
  localRevisionByKey: Map<string, number>;
  committedRevisionByKey: Map<string, number>;
  dirtyKeys: Set<string>;
  writeSequenceByKey: Map<string, number>;
  loadedWriteEpochByKey: Map<string, number>;
  loadedWriterIdByKey: Map<string, string | null>;
  confirmedWriteEpochByKey: Map<string, number>;
  confirmedWriteSequenceByKey: Map<string, number>;
  confirmedWriterIdByKey: Map<string, string | null>;
  activeWriteEpochByKey: Map<string, number>;
  staleConflictByKey: Map<string, LayoutStaleConflictInfo>;
  pendingTimersByKey: Map<string, ReturnType<typeof setTimeout>>;
  pendingPayloadByKey: Map<string, LayoutPendingPayload>;
  queuedSaveByKey: Map<string, LayoutQueuedSave>;
  inFlightPromiseByKey: Map<string, Promise<void>>;
  inFlightRevisionByKey: Map<string, number>;
  inFlightSaves: Set<Promise<void>>;
}

/** 读取当前激活作用域的隔离缓存键 */
export function activeLayoutKey(state: LayoutStoreState): string {
  return makeLayoutScopeKey(state.activeRepoId, state.windowKind);
}
