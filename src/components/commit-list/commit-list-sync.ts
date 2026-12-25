// 提交历史列表外部 props 与控制器同步逻辑：repoId/refName/refreshSeq/selectedOid 的 Runes 副作用纯函数化
import type { CommitSummaryEntry } from '$lib/ipc_m11';
import { normalizeCommitOid } from './commit-list-refs';
import type { CommitListController } from './commit-list-types';

/** 提交列表外部 prop 同步游标状态 */
export interface CommitListPropSyncState {
  lastSyncedRepoId: string | null | undefined;
  lastAppliedRefProp: string | null | undefined;
  lastAppliedSelectedProp: string | null | undefined;
  lastAppliedRefreshSeq: number | undefined;
}

/** 创建初始空同步游标状态 */
export function createCommitListPropSyncState(): CommitListPropSyncState {
  return {
    lastSyncedRepoId: undefined,
    lastAppliedRefProp: undefined,
    lastAppliedSelectedProp: undefined,
    lastAppliedRefreshSeq: undefined,
  };
}

/** 将外部 repoId/refName/refreshSeq 同步到控制器与本地状态（保持原 $effect 语义） */
export function syncCommitListContextParams(params: {
  current: CommitListController | null;
  state: CommitListPropSyncState;
  hasRepoIdProp: boolean;
  nextRepoId: string | null;
  nextRefProp: string | null | undefined;
  nextRefreshSeq: number | undefined;
  refControlled: boolean;
  selectionControlled: boolean;
  shouldAutoLoad: boolean;
  localRefName: string | null;
  scrollContainerEl: HTMLDivElement | null;
  onSetLocalRefName: (value: string | null) => void;
  onSetUserScrollTop: (value: number | null) => void;
  onSetLocalSelectedOid: (value: string | null) => void;
  onSelectCommit?: (entry: CommitSummaryEntry | null) => void;
}): void {
  const {
    current,
    state,
    hasRepoIdProp,
    nextRepoId,
    nextRefProp,
    nextRefreshSeq,
    refControlled,
    selectionControlled,
    shouldAutoLoad,
  } = params;

  if (!hasRepoIdProp && nextRefProp === undefined && nextRefreshSeq === undefined) {
    return;
  }

  let localRefName = params.localRefName;

  const repoChanged =
    hasRepoIdProp &&
    state.lastSyncedRepoId !== undefined &&
    state.lastSyncedRepoId !== nextRepoId;
  const shouldSyncRefProp =
    nextRefProp !== undefined && (refControlled || nextRefProp !== state.lastAppliedRefProp);

  if (shouldSyncRefProp) {
    state.lastAppliedRefProp = nextRefProp;
    if (!refControlled) {
      localRefName = nextRefProp;
      params.onSetLocalRefName(nextRefProp);
    }
  } else if (repoChanged && !refControlled) {
    localRefName = null;
    params.onSetLocalRefName(null);
  }

  const resolvedRef: string | null = refControlled
    ? (nextRefProp ?? null)
    : nextRefProp !== undefined && shouldSyncRefProp
      ? (nextRefProp ?? null)
      : localRefName;

  if (repoChanged) {
    params.onSetUserScrollTop(null);
    if (params.scrollContainerEl !== null) {
      params.scrollContainerEl.scrollTop = 0;
    }
    if (!selectionControlled) {
      params.onSetLocalSelectedOid(null);
    }
    params.onSelectCommit?.(null);
  }

  if (hasRepoIdProp) {
    state.lastSyncedRepoId = nextRepoId;
  }

  const prevControllerRepoId = current?.getState().repoId ?? null;
  const prevControllerRefName = current?.getState().refName ?? null;
  const normalizedResolvedRef =
    resolvedRef !== null && resolvedRef.trim().length > 0 ? resolvedRef.trim() : null;
  const contextChanged =
    (hasRepoIdProp && nextRepoId !== prevControllerRepoId) ||
    (shouldSyncRefProp && normalizedResolvedRef !== prevControllerRefName);

  let refreshTriggered = false;
  if (nextRefreshSeq !== undefined) {
    if (state.lastAppliedRefreshSeq === undefined) {
      state.lastAppliedRefreshSeq = nextRefreshSeq;
    } else if (nextRefreshSeq !== state.lastAppliedRefreshSeq) {
      state.lastAppliedRefreshSeq = nextRefreshSeq;
      refreshTriggered = true;
    }
  } else {
    state.lastAppliedRefreshSeq = undefined;
  }

  if (current !== null) {
    if (hasRepoIdProp && (contextChanged || !refreshTriggered)) {
      void current.setContext(nextRepoId, resolvedRef, { autoLoad: shouldAutoLoad });
    } else if (shouldSyncRefProp && (contextChanged || !refreshTriggered)) {
      void current.setRefName(resolvedRef, { autoLoad: shouldAutoLoad });
    }
    if (refreshTriggered && !contextChanged && current.getState().repoId !== null) {
      void current.refresh();
    }
  }
}

/** 将外部 selectedOid prop 同步到内部控制器（跳过与控制器当前值一致的冗余同步） */
export function syncCommitListSelectedParam(params: {
  current: CommitListController | null;
  state: CommitListPropSyncState;
  selectedOid: string | null | undefined;
  selectionControlled: boolean;
  onSetLocalSelectedOid: (value: string | null) => void;
}): void {
  const { current, state, selectedOid: nextSelectedProp, selectionControlled } = params;
  const shouldSync =
    nextSelectedProp !== undefined &&
    (selectionControlled || nextSelectedProp !== state.lastAppliedSelectedProp);
  if (!shouldSync) {
    return;
  }
  state.lastAppliedSelectedProp = nextSelectedProp;
  const normalizedNext =
    nextSelectedProp !== null && nextSelectedProp !== undefined && nextSelectedProp.trim().length > 0
      ? normalizeCommitOid(nextSelectedProp)
      : null;
  if (current !== null) {
    if (normalizedNext !== current.getState().selectedOid) {
      current.selectCommit(normalizedNext);
    }
  } else if (!selectionControlled) {
    params.onSetLocalSelectedOid(normalizedNext);
  }
}
