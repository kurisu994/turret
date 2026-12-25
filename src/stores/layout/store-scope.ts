// 布局 Store 作用域绑定、显示器对账与远端快照加载

import {
  MIN_WINDOW_WIDTH,
  normalizeCommandError,
  type CommandError,
  type WindowKind,
} from '$lib/ipc';
import { clampWindowToVisibleDisplays } from './geometry';
import { validateLayoutOwnership } from './ownership';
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
import {
  createScopedLayoutDefault,
  sanitizeLayoutSnapshot,
} from './sanitize';
import { activeLayoutKey, type LayoutStoreState } from './state-model';
import {
  clearPendingTimer,
  flushLeavingScopeIfNeeded,
  hasUnconfirmedScopeState,
} from './store-persistence';
import type {
  DisplayRect,
  LayoutStaleConflictInfo,
  VersionedLayoutSnapshot,
} from './types';

/**
 * 校验当前 Store 是否精确处于指定的 (repoId, state.selectionEpoch) 作用域（10F P0-04）：
 * 供异步显示器查询、布局恢复与拖动提交双重校对，杜绝切仓竞态串写旧仓。
 */
export function matchesScope(
state: LayoutStoreState,
  expectedRepoId: string | null,
  expectedSelectionEpoch?: number,
): boolean {
  if (state.activeRepoId !== normalizeRepoId(expectedRepoId)) {
    return false;
  }
  if (
    expectedSelectionEpoch !== undefined &&
    state.selectionEpoch !== expectedSelectionEpoch
  ) {
    return false;
  }
  return true;
}

/**
 * 切仓前同步切换并冻结目标布局作用域（10F P0-04）：
 * - 在任何异步显示器查询（listMonitors）或磁盘加载之前同步绑定目标 repoId 与递增 state.selectionEpoch；
 * - 立即冲刷旧仓未落盘脏编辑（非暂停态）、作废旧仓在途 load 回调并隔离当前内存视图。
 */
export function bindRepoScope(
state: LayoutStoreState,
  repoId: string | null,
  scopeOptions?: {
    windowKind?: WindowKind;
    selectionEpoch?: number;
  },
): number {
  const targetRepoId = normalizeRepoId(repoId);
  const targetWindowKind: WindowKind = isValidWindowKind(scopeOptions?.windowKind)
    ? scopeOptions.windowKind
    : state.windowKind;

  const requestedEpoch = scopeOptions?.selectionEpoch;
  if (
    requestedEpoch !== undefined &&
    isPositiveSafeInteger(requestedEpoch) &&
    requestedEpoch < state.selectionEpoch
  ) {
    return state.selectionEpoch;
  }

  const prevKey = activeLayoutKey(state);
  const nextKey = makeLayoutScopeKey(targetRepoId, targetWindowKind);
  const nextEpoch =
    requestedEpoch !== undefined && isPositiveSafeInteger(requestedEpoch)
      ? requestedEpoch
      : prevKey !== nextKey || state.selectionEpoch === 0
        ? state.selectionEpoch + 1
        : state.selectionEpoch;

  const scopeChanged = prevKey !== nextKey || nextEpoch !== state.selectionEpoch;
  if (!scopeChanged) {
    return state.selectionEpoch;
  }

  if (prevKey !== nextKey) {
    flushLeavingScopeIfNeeded(state, prevKey);
  }

  state.loadGeneration += 1;
  state.activeRepoId = targetRepoId;
  state.windowKind = targetWindowKind;
  state.selectionEpoch = nextEpoch;
  state.lastError = null;
  state.isLoading = false;
  state.isSaving = state.inFlightPromiseByKey.has(nextKey);
  state.staleConflict = state.staleConflictByKey.get(nextKey) ?? null;

  if (prevKey !== nextKey) {
    const cached = state.layoutCache.get(nextKey);
    state.layout = cached
      ? cloneLayout(cached)
      : createScopedLayoutDefault(targetRepoId, targetWindowKind);
    state.isDirty = state.dirtyKeys.has(nextKey);
  }

  return state.selectionEpoch;
}

/**
 * 在原生窗口 applyGeometry 完成后，依据实测视口宽度对账三栏比例与 Working Copy 上下分栏比例（10F P0-02）：
 * - 仅更新视口宽与像素列宽投影，不标脏、不触发额外落盘；
 * - 若作用域已切换或当前作用域已存在新的用户手拖编辑，绝不覆盖用户操作。
 */
export function reconcileRestoredViewport(
state: LayoutStoreState,
  actualViewportWidth: number,
  restoredRatios?: {
    sidebarRatio?: number;
    middleRatio?: number;
    rightRatio?: number;
    workingCopyComposerRatio?: number;
  },
  scopeCheck?: {
    expectedRepoId?: string | null;
    expectedSelectionEpoch?: number;
  },
): VersionedLayoutSnapshot {
  if (
    scopeCheck?.expectedRepoId !== undefined &&
    normalizeRepoId(scopeCheck.expectedRepoId) !== state.activeRepoId
  ) {
    return cloneLayout(state.layout);
  }
  if (
    scopeCheck?.expectedSelectionEpoch !== undefined &&
    state.selectionEpoch !== scopeCheck.expectedSelectionEpoch
  ) {
    return cloneLayout(state.layout);
  }

  if (isPositiveFiniteNumber(actualViewportWidth)) {
    state.viewportWidth = roundLogicalPx(actualViewportWidth);
    state.hasExplicitViewportWidth = true;
  }

  const activeKey = activeLayoutKey(state);
  if (hasUnconfirmedScopeState(state, activeKey)) {
    return cloneLayout(state.layout);
  }

  const effectiveWidth = isPositiveFiniteNumber(actualViewportWidth)
    ? Math.max(MIN_WINDOW_WIDTH, roundLogicalPx(actualViewportWidth))
    : Math.max(MIN_WINDOW_WIDTH, state.viewportWidth);

  const candidate: VersionedLayoutSnapshot = {
    ...state.layout,
    width: effectiveWidth,
    sidebarRatio: restoredRatios?.sidebarRatio ?? state.layout.sidebarRatio,
    middleRatio: restoredRatios?.middleRatio ?? state.layout.middleRatio,
    rightRatio: restoredRatios?.rightRatio ?? state.layout.rightRatio,
    workingCopyComposerRatio:
      restoredRatios?.workingCopyComposerRatio ?? state.layout.workingCopyComposerRatio,
  };

  const reconciled = sanitizeLayoutSnapshot(candidate, state.layout, {
    referenceViewportWidth: effectiveWidth,
  }).snapshot;

  state.layout = reconciled;
  state.layoutCache.set(activeKey, cloneLayout(reconciled));
  return cloneLayout(reconciled);
}

/** 判断远端加载快照的版本三元组是否严格新于（或冲突于）当前作用域已确认基线（10I P0-10） */
export function isRemoteVersionNewerThanBaseline(
_state: LayoutStoreState,
  remoteWriter: string | null,
  remoteEpoch: number,
  remoteSeq: number,
  baseWriter: string | null,
  baseEpoch: number,
  baseSeq: number,
): boolean {
  if (remoteEpoch === 0 && remoteSeq === 0 && remoteWriter === null) {
    return false;
  }
  if (remoteEpoch > baseEpoch) {
    return true;
  }
  if (remoteSeq > baseSeq) {
    return true;
  }
  if (
    remoteEpoch === baseEpoch &&
    remoteEpoch > 0 &&
    remoteWriter !== null &&
    remoteWriter !== baseWriter
  ) {
    return true;
  }
  return false;
}

/** 将远端已采纳的布局内容与其并发版本三元组原子绑定写入本地元数据（10I P0-10） */
export function adoptRemoteVersionMetadata(
state: LayoutStoreState,
  key: string,
  remoteWriter: string | null,
  remoteEpoch: number,
  remoteSeq: number,
): void {
  state.loadedWriteEpochByKey.set(key, remoteEpoch);
  state.loadedWriterIdByKey.set(key, remoteWriter);
  state.confirmedWriteEpochByKey.set(key, remoteEpoch);
  state.confirmedWriteSequenceByKey.set(key, remoteSeq);
  state.confirmedWriterIdByKey.set(key, remoteWriter);

  // 若为同 writer 沿用其 epoch，新 writer 接管则自加载代际递增 +1
  if (remoteWriter === state.writerId && isPositiveSafeInteger(remoteEpoch)) {
    state.activeWriteEpochByKey.set(
      key,
      Math.max(state.activeWriteEpochByKey.get(key) ?? 0, remoteEpoch),
    );
  } else {
    state.activeWriteEpochByKey.set(
      key,
      Math.max(state.activeWriteEpochByKey.get(key) ?? 0, remoteEpoch + 1),
    );
  }

  if (isPositiveSafeInteger(remoteSeq)) {
    state.writeSequenceByKey.set(
      key,
      Math.max(state.writeSequenceByKey.get(key) ?? 0, remoteSeq),
    );
  }
}

/** 切换到目标仓库（或 null 全局）与窗口类型并异步加载持久化布局 */
export async function loadForRepo(
state: LayoutStoreState,
  repoId: string | null,
  loadOptions?: {
    windowKind?: WindowKind;
    displays?: readonly DisplayRect[];
    sourceScaleFactor?: number;
    selectionEpoch?: number;
    /** 显式强制重载远端快照并丢弃本地未确认脏改动（用于解决 state.staleConflict 冲突恢复，10I P0-10） */
    forceReload?: boolean;
  },
): Promise<VersionedLayoutSnapshot> {
  const targetRepoId = normalizeRepoId(repoId);
  const targetWindowKind: WindowKind = isValidWindowKind(loadOptions?.windowKind)
    ? loadOptions.windowKind
    : state.windowKind;

  // 拦截过期的 state.selectionEpoch 加载调用，杜绝切仓竞态回写旧仓
  if (
    loadOptions?.selectionEpoch !== undefined &&
    isPositiveSafeInteger(loadOptions.selectionEpoch) &&
    loadOptions.selectionEpoch < state.selectionEpoch
  ) {
    return cloneLayout(state.layout);
  }

  const prevKey = activeLayoutKey(state);
  const nextKey = makeLayoutScopeKey(targetRepoId, targetWindowKind);

  const generationBeforeBind = state.loadGeneration;
  if (
    prevKey !== nextKey ||
    (loadOptions?.selectionEpoch !== undefined &&
      isPositiveSafeInteger(loadOptions.selectionEpoch) &&
      loadOptions.selectionEpoch !== state.selectionEpoch)
  ) {
    bindRepoScope(state, targetRepoId, {
      windowKind: targetWindowKind,
      selectionEpoch: loadOptions?.selectionEpoch,
    });
  }

  const boundSelectionEpoch = state.selectionEpoch;

  if (state.loadGeneration === generationBeforeBind) {
    state.loadGeneration += 1;
  }
  const capturedGen = state.loadGeneration;
  const capturedEpoch = state.storeEpoch;

  state.activeRepoId = targetRepoId;
  state.windowKind = targetWindowKind;
  state.lastError = null;
  state.isLoading = true;
  state.isSaving = state.inFlightPromiseByKey.has(nextKey);
  state.staleConflict = state.staleConflictByKey.get(nextKey) ?? null;

  // 切仓立即隔离内存视图：命中本仓缓存则直接呈现（含未确认脏编辑），否则呈现干净默认基线，杜绝跨仓串值
  let didImmediateClamp = false;
  if (prevKey !== nextKey && loadOptions?.displays && loadOptions.displays.length > 0) {
    const immediateClamped = clampWindowToVisibleDisplays(
      state.layout,
      loadOptions.displays,
      {
        sourceScaleFactor: loadOptions.sourceScaleFactor,
      },
    );
    state.layout = immediateClamped;
    didImmediateClamp = true;
  }

  const capturedRevision = state.localRevisionByKey.get(nextKey) ?? 0;
  const wasStalePaused = state.staleConflictByKey.has(nextKey);
  const explicitReload = wasStalePaused || loadOptions?.forceReload === true;
  if (explicitReload) {
    clearPendingTimer(state, nextKey);
    state.queuedSaveByKey.delete(nextKey);
  }
  const hadUnconfirmedBeforeLoad = !explicitReload && hasUnconfirmedScopeState(state, nextKey);

  try {
    const loaded = await state.adapter.load(targetRepoId, targetWindowKind);

    // 严格过期回调拦截：reset、切仓、state.selectionEpoch 变更或更新的 state.loadGeneration 均拦截
    if (
      capturedEpoch !== state.storeEpoch ||
      capturedGen !== state.loadGeneration ||
      activeLayoutKey(state) !== nextKey ||
      state.selectionEpoch !== boundSelectionEpoch
    ) {
      return cloneLayout(state.layout);
    }

    // P1-02：校验加载快照归属字段与请求键严格一致，不匹配时绝不采用并拒绝静默改写归属
    const ownership = validateLayoutOwnership(loaded, targetRepoId, targetWindowKind);
    const remoteEpoch =
      ownership.valid && isPositiveSafeInteger(loaded.writeEpoch)
        ? loaded.writeEpoch
        : 0;
    const remoteWriter =
      ownership.valid && isNonEmptyString(loaded.writerId)
        ? loaded.writerId.trim()
        : null;
    const remoteSeq =
      ownership.valid && isPositiveSafeInteger(loaded.writeSequence)
        ? loaded.writeSequence
        : 0;

    // 10I P0-10：版本元数据与布局内容必须原子绑定！
    // 在尚未决定采用远端内容前，严禁提前吸收远端 (state.writerId, writeEpoch, writeSequence)。
    const editedDuringLoad = (state.localRevisionByKey.get(nextKey) ?? 0) !== capturedRevision;
    const hasUnconfirmedNow =
      (!explicitReload && hasUnconfirmedScopeState(state, nextKey)) || editedDuringLoad;
    const hasUnconfirmedLocal = hadUnconfirmedBeforeLoad || hasUnconfirmedNow;

    if (hasUnconfirmedLocal) {
      const baseWriter = state.confirmedWriterIdByKey.get(nextKey) ?? null;
      const baseEpoch = state.confirmedWriteEpochByKey.get(nextKey) ?? 0;
      const baseSeq = state.confirmedWriteSequenceByKey.get(nextKey) ?? 0;
      const remoteIsNewer =
        ownership.valid &&
        isRemoteVersionNewerThanBaseline(state,
          remoteWriter,
          remoteEpoch,
          remoteSeq,
          baseWriter,
          baseEpoch,
          baseSeq,
        );

      if (remoteIsNewer) {
        // 10I P0-10：本地存在未确认脏修订且远端版本更新 -> 严禁吸收远端版本再写回旧内容，
        // 立即进入 state.staleConflict 暂停态并清空待写队列，由显式 reload/解决冲突恢复！
        clearPendingTimer(state, nextKey);
        state.queuedSaveByKey.delete(nextKey);
        const localEpoch =
          state.activeWriteEpochByKey.get(nextKey) ??
          state.confirmedWriteEpochByKey.get(nextKey) ??
          0;
        const localSeq = state.writeSequenceByKey.get(nextKey) ?? 0;
        const conflictErr: CommandError = {
          code: 'StaleState',
          message:
            '检测到远端存在更新的布局版本且本地存在未确认修改，已暂停写盘并清空待写队列，请显式重新加载以解决冲突',
          retryable: false,
          details: {
            reason: 'stale_remote_layout_on_load',
            existingWriterId: remoteWriter,
            existingWriteEpoch: remoteEpoch > 0 ? remoteEpoch : null,
            existingWriteSequence: remoteSeq > 0 ? remoteSeq : null,
            localWriterId: state.writerId,
            localWriteEpoch: localEpoch,
            localWriteSequence: localSeq,
          },
        };
        const conflict: LayoutStaleConflictInfo = {
          scopeKey: nextKey,
          repoId: targetRepoId,
          windowKind: targetWindowKind,
          localWriterId: state.writerId,
          localWriteEpoch: localEpoch,
          localWriteSequence: localSeq,
          existingWriterId: remoteWriter,
          existingWriteEpoch: remoteEpoch > 0 ? remoteEpoch : null,
          existingWriteSequence: remoteSeq > 0 ? remoteSeq : null,
          error: conflictErr,
        };
        state.staleConflictByKey.set(nextKey, conflict);
        state.dirtyKeys.add(nextKey);
        state.staleConflict = conflict;
        state.lastError = conflictErr;
        state.isDirty = true;
        state.isLoading = false;
        state.isSaving = state.inFlightPromiseByKey.has(nextKey);
        return cloneLayout(state.layout);
      }

      // 远端版本并未更新（如本地未落盘脏改动遇到旧盘/默认快照）：继续保留本地脏内容且不篡改版本元数据
      state.isLoading = false;
      state.isDirty = state.dirtyKeys.has(nextKey);
      state.isSaving = state.inFlightPromiseByKey.has(nextKey);
      if (!didImmediateClamp && loadOptions?.displays && loadOptions.displays.length > 0) {
        const clampedKeep = clampWindowToVisibleDisplays(state.layout, loadOptions.displays, {
          sourceScaleFactor: loadOptions.sourceScaleFactor,
        });
        state.layout = clampedKeep;
        state.layoutCache.set(nextKey, cloneLayout(clampedKeep));
      }
      return cloneLayout(state.layout);
    }

    const hasExplicitOlderWriteSeq =
      !explicitReload &&
      ownership.valid &&
      isPositiveSafeInteger(loaded.writeSequence) &&
      loaded.writeSequence < (state.writeSequenceByKey.get(nextKey) ?? 0);

    if (hasExplicitOlderWriteSeq) {
      state.isLoading = false;
      state.isDirty = state.dirtyKeys.has(nextKey);
      state.isSaving = state.inFlightPromiseByKey.has(nextKey);
      if (!didImmediateClamp && loadOptions?.displays && loadOptions.displays.length > 0) {
        const clampedKeep = clampWindowToVisibleDisplays(state.layout, loadOptions.displays, {
          sourceScaleFactor: loadOptions.sourceScaleFactor,
        });
        state.layout = clampedKeep;
        state.layoutCache.set(nextKey, cloneLayout(clampedKeep));
      }
      return cloneLayout(state.layout);
    }

    // 仅在此处确认采用远端快照内容时，才原子绑定远端版本三元组 (state.writerId, writeEpoch, writeSequence)
    if (ownership.valid) {
      adoptRemoteVersionMetadata(state, nextKey, remoteWriter, remoteEpoch, remoteSeq);
    }

    const fallback = createScopedLayoutDefault(targetRepoId, targetWindowKind);
    const sanitized = ownership.valid
      ? stripExpectedBaseFields(
          sanitizeLayoutSnapshot(loaded, fallback, {
            referenceViewportWidth: state.hasExplicitViewportWidth ? state.viewportWidth : undefined,
          }).snapshot,
        )
      : fallback;

    // 10F P0-02 / 10I P1-08：窗口恢复链路唯一一次可见屏钳位；快照未记录来源 DPI 时不缩放逻辑尺寸
    const finalSnapshot =
      loadOptions?.displays && loadOptions.displays.length > 0
        ? clampWindowToVisibleDisplays(sanitized, loadOptions.displays, {
            sourceScaleFactor: loadOptions.sourceScaleFactor,
          })
        : sanitized;

    state.layout = finalSnapshot;
    if (!state.hasExplicitViewportWidth) {
      state.viewportWidth = finalSnapshot.width;
    }
    state.layoutCache.set(nextKey, cloneLayout(finalSnapshot));
    state.staleConflictByKey.delete(nextKey);
    state.staleConflict = null;
    state.dirtyKeys.delete(nextKey);
    state.committedRevisionByKey.set(nextKey, state.localRevisionByKey.get(nextKey) ?? 0);
    state.isDirty = false;
    state.isLoading = false;
    state.isSaving = state.inFlightPromiseByKey.has(nextKey);
    state.lastError = null;
    return cloneLayout(finalSnapshot);
  } catch (err) {
    if (
      capturedEpoch !== state.storeEpoch ||
      capturedGen !== state.loadGeneration ||
      activeLayoutKey(state) !== nextKey ||
      state.selectionEpoch !== boundSelectionEpoch
    ) {
      return cloneLayout(state.layout);
    }

    state.isLoading = false;
    state.isSaving = state.inFlightPromiseByKey.has(nextKey);
    if (
      hadUnconfirmedBeforeLoad ||
      hasUnconfirmedScopeState(state, nextKey) ||
      (state.localRevisionByKey.get(nextKey) ?? 0) !== capturedRevision
    ) {
      state.isDirty = state.dirtyKeys.has(nextKey);
      return cloneLayout(state.layout);
    }

    state.lastError = normalizeCommandError(err);
    return cloneLayout(state.layout);
  }
}

/** 显式从远端重载并解决当前作用域的过期写入冲突（原子采纳远端内容与版本并解除写盘暂停，10I P0-10） */
export function resolveStaleConflictByReload(
state: LayoutStoreState,
  repoId: string | null = state.activeRepoId,
  reloadOptions?: {
    windowKind?: WindowKind;
    displays?: readonly DisplayRect[];
    sourceScaleFactor?: number;
  },
): Promise<VersionedLayoutSnapshot> {
  return loadForRepo(state, repoId, {
    ...reloadOptions,
    forceReload: true,
  });
}
