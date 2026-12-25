
// 提交历史列表状态与分页竞态控制器（游标分页、OID 去重与跨仓/切 ref 代数保护）
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import type {
  CommitHistoryCursor,
  CommitHistoryPage,
  CommitHistoryRequest,
  CommitSummaryEntry,
} from '$lib/ipc_m11';
import {
  clampHistoryPageLimit,
  deduplicateCommitEntries,
  normalizeCommitOid,
  normalizeRefName,
} from './commit-list-refs';
import {
  defaultCommitHistoryFetcher,
  validateCommitHistoryPageResponse,
} from './commit-list-virtual';
import type {
  CommitHistoryFetcher,
  CommitListController,
  CommitListControllerOptions,
  CommitListState,
  CommitListValidationFailureReason,
  ExpectedCommitHistoryContext,
} from './commit-list-types';

/**
 * 创建提交历史列表控制器：
 * - 维护游标分页、OID 严格去重、选中提交与跨仓/切 ref 代数保护；
 * - 迟到或被覆盖的分页响应一律丢弃，严禁污染当前列表或抢占当前选中提交；
 * - 切仓或关闭仓库时立即清空旧列表与游标状态。
 */
export function createCommitListController(
  options: CommitListControllerOptions = {},
): CommitListController {
  const fetcher: CommitHistoryFetcher = options.fetcher ?? defaultCommitHistoryFetcher;
  const pageLimit = clampHistoryPageLimit(options.pageLimit);
  const autoSelectFirst = options.autoSelectFirst ?? false;

  let repoId: string | null =
    typeof options.initialRepoId === 'string' && options.initialRepoId.trim().length > 0
      ? options.initialRepoId.trim()
      : null;
  let refName: string | null = normalizeRefName(options.initialRefName);
  let entries: CommitSummaryEntry[] = [];
  let nextCursor: CommitHistoryCursor | null = null;
  let hasMore = false;
  let selectedOid: string | null =
    typeof options.initialSelectedOid === 'string' &&
    options.initialSelectedOid.trim().length > 0
      ? normalizeCommitOid(options.initialSelectedOid)
      : null;
  let loadingInitial = false;
  let loadingMore = false;
  let error: CommandError | null = null;
  let stateVersion: number | null = null;
  let generation = 1;
  let requestCounter = 0;
  let selectionSeq = 0;
  let activePending: ExpectedCommitHistoryContext | null = null;
  let activeInitialPromise: Promise<CommitHistoryPage | null> | null = null;
  let activeLoadMorePromise: Promise<CommitHistoryPage | null> | null = null;
  let droppedStaleCount = 0;
  let lastDroppedReason: CommitListValidationFailureReason | null = null;
  let loadedPageCount = 0;
  let disposed = false;

  const listeners = new Set<(state: CommitListState) => void>();
  if (options.onChange) {
    listeners.add(options.onChange);
  }

  function snapshotState(): CommitListState {
    return {
      repoId,
      refName,
      entries: [...entries],
      nextCursor: nextCursor !== null ? { ...nextCursor } : null,
      hasMore,
      selectedOid,
      loadingInitial,
      loadingMore,
      error,
      stateVersion,
      generation,
      activeRequestId: activePending?.requestId ?? null,
      droppedStaleCount,
      lastDroppedReason,
      loadedPageCount,
    };
  }

  function emitChange(): void {
    const snap = snapshotState();
    for (const listener of listeners) {
      listener(snap);
    }
  }

  function resetEntriesAndPagination(clearSelection: boolean): void {
    entries = [];
    nextCursor = null;
    hasMore = false;
    loadingInitial = false;
    loadingMore = false;
    error = null;
    stateVersion = null;
    activePending = null;
    activeInitialPromise = null;
    activeLoadMorePromise = null;
    loadedPageCount = 0;
    if (clearSelection) {
      selectedOid = null;
    }
  }

  async function fetchPage(params: {
    cursor: CommitHistoryCursor | null;
    isLoadMore: boolean;
    preserveSelectionOnReplace: boolean;
  }): Promise<CommitHistoryPage | null> {
    if (disposed || repoId === null) {
      return null;
    }

    const capturedGeneration = generation;
    const capturedSelectionSeq = selectionSeq;
    const capturedRepoId = repoId;
    const capturedRefName = refName;
    requestCounter += 1;
    const requestId = `history-req-${capturedGeneration}-${requestCounter}`;

    const expected: ExpectedCommitHistoryContext = {
      repoId: capturedRepoId,
      refName: capturedRefName,
      requestId,
      generation: capturedGeneration,
      isLoadMore: params.isLoadMore,
    };

    activePending = expected;
    if (params.isLoadMore) {
      loadingMore = true;
    } else {
      loadingInitial = true;
      loadingMore = false;
    }
    error = null;

    const requestPayload: CommitHistoryRequest = {
      repoId: capturedRepoId,
      refName: capturedRefName,
      cursor: params.cursor !== null ? { ...params.cursor } : null,
      limit: pageLimit,
      requestId,
    };

    let promiseRef: Promise<CommitHistoryPage | null> | null = null;
    promiseRef = (async (): Promise<CommitHistoryPage | null> => {
      try {
        const response = await fetcher(requestPayload);

        // 竞态检查 1：组件卸载、切仓/切 ref 导致代数变化或已有更新请求覆盖
        if (disposed) {
          droppedStaleCount += 1;
          lastDroppedReason = 'disposed';
          return null;
        }
        if (capturedGeneration !== generation) {
          droppedStaleCount += 1;
          lastDroppedReason = 'generation_mismatch';
          emitChange();
          return null;
        }
        if (activePending === null || activePending.requestId !== requestId) {
          droppedStaleCount += 1;
          lastDroppedReason = 'superseded_request';
          emitChange();
          return null;
        }

        // 竞态检查 2：响应体自身 repoId / refName / requestId 强绑定校验
        const validation = validateCommitHistoryPageResponse(response, expected);
        if (!validation.valid) {
          droppedStaleCount += 1;
          lastDroppedReason = validation.reason;
          if (params.isLoadMore) {
            loadingMore = false;
          } else {
            loadingInitial = false;
          }
          activePending = null;
          emitChange();
          return null;
        }

        const mergedEntries = params.isLoadMore
          ? deduplicateCommitEntries(entries, response.entries)
          : deduplicateCommitEntries([], response.entries);

        entries = mergedEntries;
        nextCursor = response.nextCursor !== null ? { ...response.nextCursor } : null;
        hasMore = Boolean(response.hasMore && response.nextCursor !== null);
        stateVersion = response.stateVersion;
        loadedPageCount = params.isLoadMore ? loadedPageCount + 1 : 1;
        loadingInitial = false;
        loadingMore = false;
        error = null;
        activePending = null;

        // 对包括 preserveSelectionOnReplace 在内的所有首页自动选择统一执行 selectionSeq 代次检查；
        // 续页绝不抢占既有选中，首页刷新也绝不抢走第二页或尚未重新加载到的用户选中项（R1-P1-12）
        let autoSelectedEntry: CommitSummaryEntry | null = null;
        if (!params.isLoadMore && selectionSeq === capturedSelectionSeq) {
          if (
            params.preserveSelectionOnReplace &&
            selectedOid !== null &&
            !mergedEntries.some((item) => normalizeCommitOid(item.oid) === selectedOid)
          ) {
            // 仅当全部历史已加载完（hasMore === false）确认原选中已不存在于当前 ref 时才回退；
            // 若仍有未重载后续分页（hasMore === true），保留用户原选中（如第二页提交）绝不抢回
            if (!hasMore) {
              if (autoSelectFirst && mergedEntries.length > 0) {
                selectedOid = normalizeCommitOid(mergedEntries[0].oid);
                autoSelectedEntry = mergedEntries[0];
              } else {
                selectedOid = null;
              }
            }
          } else if (
            autoSelectFirst &&
            selectedOid === null &&
            mergedEntries.length > 0
          ) {
            selectedOid = normalizeCommitOid(mergedEntries[0].oid);
            autoSelectedEntry = mergedEntries[0];
          }
        }

        emitChange();
        if (autoSelectedEntry !== null) {
          options.onAutoSelect?.(autoSelectedEntry);
        }
        return response;
      } catch (err) {
        if (disposed) {
          droppedStaleCount += 1;
          lastDroppedReason = 'disposed';
          return null;
        }
        if (capturedGeneration !== generation) {
          droppedStaleCount += 1;
          lastDroppedReason = 'generation_mismatch';
          emitChange();
          return null;
        }
        if (activePending === null || activePending.requestId !== requestId) {
          droppedStaleCount += 1;
          lastDroppedReason = 'superseded_request';
          emitChange();
          return null;
        }

        if (params.isLoadMore) {
          loadingMore = false;
        } else {
          loadingInitial = false;
        }
        activePending = null;
        error = normalizeCommandError(err);
        emitChange();
        return null;
      } finally {
        if (activeInitialPromise === promiseRef) {
          activeInitialPromise = null;
        }
        if (activeLoadMorePromise === promiseRef) {
          activeLoadMorePromise = null;
        }
      }
    })();

    if (params.isLoadMore) {
      activeLoadMorePromise = promiseRef;
    } else {
      activeInitialPromise = promiseRef;
    }
    emitChange();
    return await promiseRef;
  }

  async function loadInitial(): Promise<CommitHistoryPage | null> {
    if (disposed || repoId === null) {
      return null;
    }
    if (loadingInitial && activeInitialPromise !== null) {
      return await activeInitialPromise;
    }
    generation += 1;
    resetEntriesAndPagination(false);
    return await fetchPage({
      cursor: null,
      isLoadMore: false,
      preserveSelectionOnReplace: true,
    });
  }

  async function loadMore(): Promise<CommitHistoryPage | null> {
    if (disposed || repoId === null) {
      return null;
    }
    if (loadingInitial) {
      return null;
    }
    if (loadingMore && activeLoadMorePromise !== null) {
      return await activeLoadMorePromise;
    }
    if (!hasMore || nextCursor === null) {
      return null;
    }
    return await fetchPage({
      cursor: nextCursor,
      isLoadMore: true,
      preserveSelectionOnReplace: true,
    });
  }

  async function refresh(): Promise<CommitHistoryPage | null> {
    if (disposed || repoId === null) {
      return null;
    }
    generation += 1;
    activePending = null;
    activeInitialPromise = null;
    activeLoadMorePromise = null;
    loadingMore = false;
    nextCursor = null;
    hasMore = false;
    return await fetchPage({
      cursor: null,
      isLoadMore: false,
      preserveSelectionOnReplace: true,
    });
  }

  async function setContext(
    nextRepoIdInput: string | null,
    nextRefNameInput?: string | null,
    setOptions: { autoLoad?: boolean } = {},
  ): Promise<CommitHistoryPage | null> {
    const normalizedRepoId =
      typeof nextRepoIdInput === 'string' && nextRepoIdInput.trim().length > 0
        ? nextRepoIdInput.trim()
        : null;
    const normalizedRef =
      nextRefNameInput !== undefined ? normalizeRefName(nextRefNameInput) : refName;

    const repoChanged = normalizedRepoId !== repoId;
    const refChanged = normalizedRef !== refName;

    // 空仓库幂等短路，避免重复递增代数与无效广播
    if (
      !repoChanged &&
      !refChanged &&
      normalizedRepoId === null &&
      entries.length === 0 &&
      !loadingInitial &&
      !loadingMore &&
      error === null
    ) {
      return null;
    }

    // 同仓同 ref 且已有数据或在途首页请求时复用，不重复发请求
    if (!repoChanged && !refChanged) {
      if (loadingInitial && activeInitialPromise !== null) {
        return await activeInitialPromise;
      }
      if (loadedPageCount > 0 || setOptions.autoLoad === false) {
        return null;
      }
      return await fetchPage({
        cursor: null,
        isLoadMore: false,
        preserveSelectionOnReplace: true,
      });
    }

    generation += 1;
    repoId = normalizedRepoId;
    refName = normalizedRepoId === null ? null : normalizedRef;
    // 切仓或切换 ref 时立即清空旧列表与旧选中，防止跨仓/跨分支残留
    resetEntriesAndPagination(true);
    emitChange();

    if (repoId === null || setOptions.autoLoad === false) {
      return null;
    }
    return await fetchPage({
      cursor: null,
      isLoadMore: false,
      preserveSelectionOnReplace: false,
    });
  }

  async function setRefName(
    nextRefNameInput: string | null,
    setOptions: { autoLoad?: boolean } = {},
  ): Promise<CommitHistoryPage | null> {
    return await setContext(repoId, nextRefNameInput, setOptions);
  }

  function selectCommit(oid: string | null): CommitSummaryEntry | null {
    const normalized =
      oid !== null && oid.trim().length > 0 ? normalizeCommitOid(oid) : null;
    if (normalized === null) {
      // 冗余的 null -> null 同步绝不推进 selectionSeq，避免受控初始 selectedOid=null 阻断首条自动选择（R1-P1-12）
      if (selectedOid === null) {
        return null;
      }
      selectionSeq += 1;
      selectedOid = null;
      emitChange();
      return null;
    }
    selectionSeq += 1;
    const matched =
      entries.find((entry) => normalizeCommitOid(entry.oid) === normalized) ?? null;
    if (selectedOid !== normalized) {
      selectedOid = normalized;
      emitChange();
    }
    return matched;
  }

  function clear(): void {
    generation += 1;
    repoId = null;
    refName = null;
    resetEntriesAndPagination(true);
    emitChange();
  }

  function subscribe(listener: (state: CommitListState) => void): () => void {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    generation += 1;
    activePending = null;
    activeInitialPromise = null;
    activeLoadMorePromise = null;
    listeners.clear();
  }

  return {
    getState: snapshotState,
    subscribe,
    setContext,
    setRefName,
    loadInitial,
    loadMore,
    refresh,
    selectCommit,
    clear,
    dispose,
  };
}
