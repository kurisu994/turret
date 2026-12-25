// 布局 Store 单飞串行保存队列、冲突暂停与作用域查询

import {
  DEFAULT_MAIN_LAYOUT,
  MIN_WINDOW_WIDTH,
  normalizeCommandError,
  type CommandError,
  type WindowKind,
} from '$lib/ipc';
import {
  cloneLayout,
  isNonEmptyString,
  isPositiveFiniteNumber,
  isPositiveSafeInteger,
  isValidWindowKind,
  makeLayoutScopeKey,
  normalizeRepoId,
  roundLogicalPx,
  stripExpectedBaseFields,
} from './primitives';
import { sanitizeLayoutSnapshot } from './sanitize';
import { activeLayoutKey, type LayoutStoreState } from './state-model';
import type {
  LayoutConfirmedBaseline,
  LayoutStaleConflictInfo,
  VersionedLayoutSnapshot,
} from './types';

/** 清理指定作用域待防抖定时器并移除未落盘载荷 */
export function clearPendingTimer(state: LayoutStoreState, key: string): void {
  const timer = state.pendingTimersByKey.get(key);
  if (timer !== undefined) {
    clearTimeout(timer);
    state.pendingTimersByKey.delete(key);
  }
  state.pendingPayloadByKey.delete(key);
}

/** 判断指定作用域是否存在尚未确认落盘的本地状态 */
export function hasUnconfirmedScopeState(state: LayoutStoreState, key: string): boolean {
  const localRev = state.localRevisionByKey.get(key) ?? 0;
  const committedRev = state.committedRevisionByKey.get(key) ?? 0;
  return (
    state.dirtyKeys.has(key) ||
    localRev > committedRev ||
    state.inFlightPromiseByKey.has(key) ||
    state.queuedSaveByKey.has(key) ||
    state.pendingPayloadByKey.has(key)
  );
}

/** 解析当前实例在指定作用域下应使用的 writeEpoch（同 writer 沿用当前 epoch，新 writer 接管则递增 loadedWriteEpoch + 1） */
export function resolveWriteEpochForKey(state: LayoutStoreState, key: string): number {
  const existingActive = state.activeWriteEpochByKey.get(key);
  if (existingActive !== undefined && isPositiveSafeInteger(existingActive)) {
    return existingActive;
  }
  const loadedEpoch = state.loadedWriteEpochByKey.get(key) ?? 0;
  const loadedWriter = state.loadedWriterIdByKey.get(key) ?? null;
  const nextEpoch =
    loadedWriter === state.writerId && isPositiveSafeInteger(loadedEpoch)
      ? loadedEpoch
      : loadedEpoch + 1;
  state.activeWriteEpochByKey.set(key, nextEpoch);
  return nextEpoch;
}

/** 从后端 StaleState 错误详情提取只读冲突元信息（仅用于冲突观测报告，严禁用于自动重编号覆盖） */
export function buildStaleConflictInfo(
state: LayoutStoreState,
  key: string,
  snapshot: VersionedLayoutSnapshot,
  localWriteEpoch: number,
  localWriteSequence: number,
  err: CommandError,
): LayoutStaleConflictInfo {
  let existingWriterId: string | null = null;
  let existingWriteEpoch: number | null = null;
  let existingWriteSequence: number | null = null;

  if (err.details !== null && typeof err.details === 'object') {
    const rawWriter: unknown = Reflect.get(err.details, 'existingWriterId');
    if (isNonEmptyString(rawWriter)) {
      existingWriterId = rawWriter.trim();
    }
    const rawEpoch: unknown = Reflect.get(err.details, 'existingWriteEpoch');
    if (isPositiveSafeInteger(rawEpoch)) {
      existingWriteEpoch = rawEpoch;
    }
    const rawSeq: unknown = Reflect.get(err.details, 'existingWriteSequence');
    if (isPositiveSafeInteger(rawSeq)) {
      existingWriteSequence = rawSeq;
    }
  }

  return {
    scopeKey: key,
    repoId: snapshot.repoId,
    windowKind: snapshot.windowKind,
    localWriterId: state.writerId,
    localWriteEpoch,
    localWriteSequence,
    existingWriterId,
    existingWriteEpoch,
    existingWriteSequence,
    error: err,
  };
}

/** 按当前作用域实际参考宽度净化快照，避免旧快照 width 压缩当前宽屏比例（P0-02） */
export function sanitizeSnapshotForKey(
state: LayoutStoreState,
  key: string,
  snapshotToSave: VersionedLayoutSnapshot,
): VersionedLayoutSnapshot {
  const useLiveViewport =
    key === activeLayoutKey(state) &&
    state.hasExplicitViewportWidth &&
    isPositiveFiniteNumber(state.viewportWidth) &&
    state.viewportWidth >= MIN_WINDOW_WIDTH;
  const effectiveWidth = useLiveViewport
    ? roundLogicalPx(state.viewportWidth)
    : Math.max(MIN_WINDOW_WIDTH, roundLogicalPx(snapshotToSave.width));
  const prepared: VersionedLayoutSnapshot = {
    ...snapshotToSave,
    width: effectiveWidth,
  };
  return sanitizeLayoutSnapshot(prepared, DEFAULT_MAIN_LAYOUT, {
    referenceViewportWidth: effectiveWidth,
  }).snapshot;
}

/** 若离开的旧作用域存在未落盘脏编辑且未进入过期暂停态，立即触发旧作用域单飞落盘 */
export function flushLeavingScopeIfNeeded(state: LayoutStoreState, prevKey: string): void {
  if (state.staleConflictByKey.has(prevKey)) {
    clearPendingTimer(state, prevKey);
    state.queuedSaveByKey.delete(prevKey);
    return;
  }
  const prevPending = state.pendingPayloadByKey.get(prevKey);
  if (prevPending !== undefined) {
    void dispatchSaveForKey(state, prevKey, prevPending.layout, prevPending.revision);
  } else if (state.dirtyKeys.has(prevKey)) {
    const prevCached = state.layoutCache.get(prevKey) ?? cloneLayout(state.layout);
    const prevRev = state.localRevisionByKey.get(prevKey) ?? 0;
    const prevCommitted = state.committedRevisionByKey.get(prevKey) ?? 0;
    const prevQueuedRev = state.queuedSaveByKey.get(prevKey)?.revision ?? -1;
    const prevInFlightRev = state.inFlightRevisionByKey.get(prevKey) ?? -1;
    const latestScheduledRev = Math.max(prevQueuedRev, prevInFlightRev);
    if (prevRev > prevCommitted && prevRev > latestScheduledRev) {
      void dispatchSaveForKey(state, prevKey, prevCached, prevRev);
    }
  }
}

/**
 * 单飞串行队列核心（10F P0-03）：
 * - 同一作用域 key 任意时刻至多存在一个在途 state.adapter.save()，每次写入附带 state.writerId / writeEpoch / writeSequence；
 * - 一旦收到 StaleState 冲突：立即暂停并清空该作用域全部待写与防抖队列、标记 state.staleConflict，
 *   绝不提取服务端新序号自动重编号重试覆盖新窗口布局！
 */
export function dispatchSaveForKey(
state: LayoutStoreState,
  key: string,
  snapshotToSave: VersionedLayoutSnapshot,
  snapshotRevision: number,
): Promise<void> {
  clearPendingTimer(state, key);

  // 过期冲突暂停态：彻底阻断后续任何自动或手动落盘，防止旧窗口覆盖新窗口
  if (state.staleConflictByKey.has(key)) {
    state.queuedSaveByKey.delete(key);
    if (key === activeLayoutKey(state)) {
      state.isSaving = false;
      state.staleConflict = state.staleConflictByKey.get(key) ?? null;
    }
    return Promise.resolve();
  }

  const cleanSnapshot = sanitizeSnapshotForKey(state, key, snapshotToSave);
  state.saveSequence += 1;

  // 若该作用域已有在途写入，则合并为待执行最新快照，绝不并发发起第二条写入
  const existingInFlight = state.inFlightPromiseByKey.get(key);
  if (existingInFlight !== undefined) {
    const existingQueued = state.queuedSaveByKey.get(key);
    if (existingQueued === undefined || snapshotRevision >= existingQueued.revision) {
      state.queuedSaveByKey.set(key, {
        layout: cloneLayout(cleanSnapshot),
        revision: snapshotRevision,
      });
    }
    if (key === activeLayoutKey(state)) {
      state.isSaving = true;
    }
    return existingInFlight;
  }

  const capturedEpoch = state.storeEpoch;
  let currentLayoutToSave = cleanSnapshot;
  let currentRevisionToSave = snapshotRevision;

  if (key === activeLayoutKey(state)) {
    state.isSaving = true;
  }

  let runnerPromise!: Promise<void>;
  runnerPromise = (async () => {
    try {
      while (true) {
        if (capturedEpoch !== state.storeEpoch) {
          return;
        }
        if (state.staleConflictByKey.has(key)) {
          clearPendingTimer(state, key);
          state.queuedSaveByKey.delete(key);
          if (key === activeLayoutKey(state)) {
            state.isSaving = false;
            state.staleConflict = state.staleConflictByKey.get(key) ?? null;
          }
          return;
        }

        const scopeWriteEpoch = resolveWriteEpochForKey(state, key);
        const nextScopeSeq = (state.writeSequenceByKey.get(key) ?? 0) + 1;
        state.writeSequenceByKey.set(key, nextScopeSeq);
        // P0-10：每次写盘携带当前已确认（仅加载采纳或保存真正成功后更新）的读取基线版本；
        // 普通 I/O 失败绝不推进 confirmed* 基线，确保迟到重试/flush(state) 仍携带原基线并由后端拦截冲突
        const confirmedBaseWriter = state.confirmedWriterIdByKey.get(key) ?? null;
        const confirmedBaseEpoch = state.confirmedWriteEpochByKey.get(key) ?? 0;
        const confirmedBaseSeq = state.confirmedWriteSequenceByKey.get(key) ?? 0;
        const payloadWithMeta: VersionedLayoutSnapshot = {
          ...stripExpectedBaseFields(currentLayoutToSave),
          writerId: state.writerId,
          writeEpoch: scopeWriteEpoch,
          writeSequence: nextScopeSeq,
        };
        if (isNonEmptyString(confirmedBaseWriter)) {
          payloadWithMeta.expectedBaseWriterId = confirmedBaseWriter.trim();
        }
        if (isPositiveSafeInteger(confirmedBaseEpoch)) {
          payloadWithMeta.expectedBaseEpoch = confirmedBaseEpoch;
        }
        if (isPositiveSafeInteger(confirmedBaseSeq)) {
          payloadWithMeta.expectedBaseSequence = confirmedBaseSeq;
        }
        state.inFlightRevisionByKey.set(key, currentRevisionToSave);

        try {
          await state.adapter.save(payloadWithMeta);

          if (capturedEpoch !== state.storeEpoch) {
            return;
          }
          if (state.staleConflictByKey.has(key)) {
            clearPendingTimer(state, key);
            state.queuedSaveByKey.delete(key);
            if (key === activeLayoutKey(state)) {
              state.isSaving = false;
              state.staleConflict = state.staleConflictByKey.get(key) ?? null;
            }
            return;
          }

          const prevCommitted = state.committedRevisionByKey.get(key) ?? 0;
          if (currentRevisionToSave > prevCommitted) {
            state.committedRevisionByKey.set(key, currentRevisionToSave);
          }
          state.loadedWriterIdByKey.set(key, state.writerId);
          state.loadedWriteEpochByKey.set(key, scopeWriteEpoch);
          state.confirmedWriterIdByKey.set(key, state.writerId);
          state.confirmedWriteEpochByKey.set(key, scopeWriteEpoch);
          state.confirmedWriteSequenceByKey.set(key, nextScopeSeq);

          // 同步更新缓存中已确认的并发元数据，但不覆写更新的本地编辑
          const cached = state.layoutCache.get(key);
          if (
            cached !== undefined &&
            (state.localRevisionByKey.get(key) ?? 0) <= currentRevisionToSave
          ) {
            cached.writerId = state.writerId;
            cached.writeEpoch = scopeWriteEpoch;
            cached.writeSequence = nextScopeSeq;
          }
          if (
            key === activeLayoutKey(state) &&
            (state.localRevisionByKey.get(key) ?? 0) <= currentRevisionToSave
          ) {
            state.layout = {
              ...state.layout,
              writerId: state.writerId,
              writeEpoch: scopeWriteEpoch,
              writeSequence: nextScopeSeq,
            };
          }

          // 若在途期间合并了更新的快照，继续串行落盘最新值
          const queued = state.queuedSaveByKey.get(key);
          if (queued !== undefined) {
            state.queuedSaveByKey.delete(key);
            currentLayoutToSave = sanitizeSnapshotForKey(state, key, queued.layout);
            currentRevisionToSave = queued.revision;
            continue;
          }

          const latestLocalRev = state.localRevisionByKey.get(key) ?? 0;
          const latestCommittedRev = state.committedRevisionByKey.get(key) ?? 0;
          if (latestLocalRev <= latestCommittedRev) {
            state.dirtyKeys.delete(key);
          }

          if (key === activeLayoutKey(state)) {
            state.isSaving = false;
            state.isDirty = state.dirtyKeys.has(key);
            state.lastError = null;
          }
          return;
        } catch (err) {
          if (capturedEpoch !== state.storeEpoch) {
            return;
          }

          const normalizedErr = normalizeCommandError(err);

          // 10F P0-03：遇到 StaleState 时立即暂停并清空该过期作用域全部待写与防抖队列，
          // 严禁读取服务端新序号自动重编号重试覆盖新窗口布局！
          if (normalizedErr.code === 'StaleState') {
            clearPendingTimer(state, key);
            state.queuedSaveByKey.delete(key);
            const conflict = buildStaleConflictInfo(state,
              key,
              payloadWithMeta,
              scopeWriteEpoch,
              nextScopeSeq,
              normalizedErr,
            );
            state.staleConflictByKey.set(key, conflict);
            state.dirtyKeys.add(key);
            if (key === activeLayoutKey(state)) {
              state.staleConflict = conflict;
              state.isSaving = false;
              state.isDirty = true;
              state.lastError = normalizedErr;
            }
            return;
          }

          // 非 StaleState 的瞬态保存失败：若已有更新的待写快照入队，则继续推进最新快照
          const queued = state.queuedSaveByKey.get(key);
          if (queued !== undefined) {
            state.queuedSaveByKey.delete(key);
            currentLayoutToSave = sanitizeSnapshotForKey(state, key, queued.layout);
            currentRevisionToSave = queued.revision;
            continue;
          }

          // 最新一次保存失败：保留 dirty 标记供后续显式 flush(state) 重试
          state.dirtyKeys.add(key);
          if (key === activeLayoutKey(state)) {
            state.isSaving = false;
            state.isDirty = true;
            state.lastError = normalizedErr;
          }
          return;
        }
      }
    } finally {
      if (state.inFlightPromiseByKey.get(key) === runnerPromise) {
        state.inFlightPromiseByKey.delete(key);
        state.inFlightRevisionByKey.delete(key);
      }
      state.inFlightSaves.delete(runnerPromise);
    }
  })();

  state.inFlightPromiseByKey.set(key, runnerPromise);
  state.inFlightSaves.add(runnerPromise);
  return runnerPromise;
}

/** 调度防抖保存（仅当配置了 state.debounceMs > 0 且作用域未因过期冲突暂停时启用） */
export function scheduleDebouncedSave(
state: LayoutStoreState,
  key: string,
  snapshotToSave: VersionedLayoutSnapshot,
  revision: number,
): void {
  clearPendingTimer(state, key);
  if (state.staleConflictByKey.has(key)) {
    return;
  }
  const snapshotCopy = cloneLayout(snapshotToSave);
  const capturedStoreEpoch = state.storeEpoch;
  const capturedSelectionEpoch = state.selectionEpoch;
  state.pendingPayloadByKey.set(key, {
    layout: snapshotCopy,
    revision,
    selectionEpoch: capturedSelectionEpoch,
  });
  const timer = setTimeout(() => {
    state.pendingTimersByKey.delete(key);
    const pending = state.pendingPayloadByKey.get(key);
    state.pendingPayloadByKey.delete(key);
    if (
      capturedStoreEpoch !== state.storeEpoch ||
      pending === undefined ||
      state.staleConflictByKey.has(key)
    ) {
      return;
    }
    if (key === activeLayoutKey(state) && state.selectionEpoch !== pending.selectionEpoch) {
      return;
    }
    void dispatchSaveForKey(state, key, pending.layout, pending.revision);
  }, state.debounceMs);
  state.pendingTimersByKey.set(key, timer);
}

/** 应用一次本地布局变更：递增本地修订号、写入隔离缓存并按需落盘（过期暂停作用域绝不自动写盘） */
export function applyLocalMutation(
state: LayoutStoreState,
  nextSnapshot: VersionedLayoutSnapshot,
  commit: boolean,
): VersionedLayoutSnapshot {
  const key = activeLayoutKey(state);
  const enforced: VersionedLayoutSnapshot = {
    ...nextSnapshot,
    repoId: state.activeRepoId,
    windowKind: state.windowKind,
  };
  const nextRevision = (state.localRevisionByKey.get(key) ?? 0) + 1;
  state.localRevisionByKey.set(key, nextRevision);
  state.dirtyKeys.add(key);

  state.layout = enforced;
  state.layoutCache.set(key, cloneLayout(enforced));
  state.isDirty = true;

  if (state.staleConflictByKey.has(key)) {
    clearPendingTimer(state, key);
    state.queuedSaveByKey.delete(key);
    return cloneLayout(enforced);
  }

  if (commit) {
    void dispatchSaveForKey(state, key, enforced, nextRevision);
  } else if (state.debounceMs > 0) {
    scheduleDebouncedSave(state, key, enforced, nextRevision);
  }

  return cloneLayout(enforced);
}

export async function commitLayout(state: LayoutStoreState, commitOptions?: {
  expectedRepoId?: string | null;
  expectedWindowKind?: WindowKind;
  expectedSelectionEpoch?: number;
}): Promise<void> {
  if (
    commitOptions?.expectedRepoId !== undefined &&
    normalizeRepoId(commitOptions.expectedRepoId) !== state.activeRepoId
  ) {
    return;
  }
  if (
    commitOptions?.expectedWindowKind !== undefined &&
    commitOptions.expectedWindowKind !== state.windowKind
  ) {
    return;
  }
  if (
    commitOptions?.expectedSelectionEpoch !== undefined &&
    commitOptions.expectedSelectionEpoch !== state.selectionEpoch
  ) {
    return;
  }

  const key = activeLayoutKey(state);
  if (state.staleConflictByKey.has(key)) {
    clearPendingTimer(state, key);
    state.queuedSaveByKey.delete(key);
    return;
  }

  const currentRev = state.localRevisionByKey.get(key) ?? 0;
  const snapshotToSave = sanitizeSnapshotForKey(state, key, {
    ...state.layout,
    repoId: state.activeRepoId,
    windowKind: state.windowKind,
  });
  state.layout = snapshotToSave;
  state.layoutCache.set(key, cloneLayout(snapshotToSave));
  await dispatchSaveForKey(state, key, snapshotToSave, currentRev);
}

/** 立即冲刷全部未暂停作用域的待防抖与脏布局落盘，并等待所有在途及排队保存结束（P0-03 / P1-01） */
export async function flush(state: LayoutStoreState): Promise<void> {
  const pendingEntries = Array.from(state.pendingPayloadByKey.entries());
  for (const [key, entry] of pendingEntries) {
    if (state.staleConflictByKey.has(key)) {
      clearPendingTimer(state, key);
      continue;
    }
    void dispatchSaveForKey(state, key, entry.layout, entry.revision);
  }

  const activeKey = activeLayoutKey(state);
  const allDirtyScopes = Array.from(state.dirtyKeys);
  for (const scopeKey of allDirtyScopes) {
    if (state.staleConflictByKey.has(scopeKey)) {
      clearPendingTimer(state, scopeKey);
      state.queuedSaveByKey.delete(scopeKey);
      continue;
    }
    const localRev = state.localRevisionByKey.get(scopeKey) ?? 0;
    const committedRev = state.committedRevisionByKey.get(scopeKey) ?? 0;
    const queuedRev = state.queuedSaveByKey.get(scopeKey)?.revision ?? -1;
    const inFlightRev = state.inFlightRevisionByKey.get(scopeKey) ?? -1;
    const latestScheduledRev = Math.max(queuedRev, inFlightRev);

    if (
      (localRev > committedRev || !state.inFlightPromiseByKey.has(scopeKey)) &&
      localRev > latestScheduledRev
    ) {
      const snapshotToSave =
        scopeKey === activeKey
          ? cloneLayout({
              ...state.layout,
              repoId: state.activeRepoId,
              windowKind: state.windowKind,
            })
          : state.layoutCache.get(scopeKey) !== undefined
            ? cloneLayout(state.layoutCache.get(scopeKey)!)
            : null;
      if (snapshotToSave !== null) {
        state.layoutCache.set(scopeKey, cloneLayout(snapshotToSave));
        void dispatchSaveForKey(state, scopeKey, snapshotToSave, localRev);
      }
    }
  }

  while (state.inFlightSaves.size > 0) {
    const batch = Array.from(state.inFlightSaves);
    await Promise.allSettled(batch);
  }
}

/** 查询指定仓库与窗口类型是否仍有未确认的脏布局修订 */
export function isScopeDirty(
state: LayoutStoreState,
  repoId: string | null,
  windowKindOverride?: WindowKind,
): boolean {
  const targetRepo = normalizeRepoId(repoId);
  const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
    ? windowKindOverride
    : state.windowKind;
  return state.dirtyKeys.has(makeLayoutScopeKey(targetRepo, targetKind));
}

/** 查询指定作用域是否存在过期写入冲突详情（不存在返回 null） */
export function getStaleConflict(
state: LayoutStoreState,
  repoId: string | null = state.activeRepoId,
  windowKindOverride?: WindowKind,
): LayoutStaleConflictInfo | null {
  const targetRepo = normalizeRepoId(repoId);
  const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
    ? windowKindOverride
    : state.windowKind;
  const conflict = state.staleConflictByKey.get(makeLayoutScopeKey(targetRepo, targetKind));
  return conflict ? { ...conflict } : null;
}

/** 查询指定作用域是否因过期写入冲突处于暂停写盘态 */
export function isScopeWritePaused(
state: LayoutStoreState,
  repoId: string | null = state.activeRepoId,
  windowKindOverride?: WindowKind,
): boolean {
  const targetRepo = normalizeRepoId(repoId);
  const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
    ? windowKindOverride
    : state.windowKind;
  return state.staleConflictByKey.has(makeLayoutScopeKey(targetRepo, targetKind));
}


/** 显式清除指定作用域的过期写入冲突暂停状态（通常在重新拉取最新快照后由调用方触发） */
export function clearStaleConflict(
state: LayoutStoreState,
  repoId: string | null = state.activeRepoId,
  windowKindOverride?: WindowKind,
): void {
  const targetRepo = normalizeRepoId(repoId);
  const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
    ? windowKindOverride
    : state.windowKind;
  const key = makeLayoutScopeKey(targetRepo, targetKind);
  state.staleConflictByKey.delete(key);
  if (key === activeLayoutKey(state)) {
    state.staleConflict = null;
  }
}

/** 读取指定作用域当前已确认的读取/持久化基线版本三元组（P0-10，仅在加载采纳或保存成功后更新） */
export function getConfirmedBaseline(
state: LayoutStoreState,
  repoId: string | null = state.activeRepoId,
  windowKindOverride?: WindowKind,
): LayoutConfirmedBaseline {
  const targetRepo = normalizeRepoId(repoId);
  const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
    ? windowKindOverride
    : state.windowKind;
  const key = makeLayoutScopeKey(targetRepo, targetKind);
  return {
    writerId: state.confirmedWriterIdByKey.get(key) ?? null,
    writeEpoch: state.confirmedWriteEpochByKey.get(key) ?? 0,
    writeSequence: state.confirmedWriteSequenceByKey.get(key) ?? 0,
  };
}

/** 读取指定作用域当前已分配的最高 writeSequence */
export function getWriteSequence(
state: LayoutStoreState,
  repoId: string | null = state.activeRepoId,
  windowKindOverride?: WindowKind,
): number {
  const targetRepo = normalizeRepoId(repoId);
  const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
    ? windowKindOverride
    : state.windowKind;
  return state.writeSequenceByKey.get(makeLayoutScopeKey(targetRepo, targetKind)) ?? 0;
}

/** 读取指定作用域当前生效的 writeEpoch */
export function getWriteEpoch(
state: LayoutStoreState,
  repoId: string | null = state.activeRepoId,
  windowKindOverride?: WindowKind,
): number {
  const targetRepo = normalizeRepoId(repoId);
  const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
    ? windowKindOverride
    : state.windowKind;
  const key = makeLayoutScopeKey(targetRepo, targetKind);
  return state.activeWriteEpochByKey.get(key) ?? state.loadedWriteEpochByKey.get(key) ?? 0;
}

/** 读取指定仓库与窗口类型已缓存的布局快照（不存在返回 null） */
export function getCachedLayout(
state: LayoutStoreState,
  repoId: string | null,
  windowKindOverride?: WindowKind,
): VersionedLayoutSnapshot | null {
  const targetRepo = normalizeRepoId(repoId);
  const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
    ? windowKindOverride
    : state.windowKind;
  const cached = state.layoutCache.get(makeLayoutScopeKey(targetRepo, targetKind));
  return cached ? cloneLayout(cached) : null;
}
