// DiffViewer 状态与竞态控制协调器：组合目标/基准调度、分片展开、高亮调度与预览句柄回收
import { normalizeCommandError } from '$lib/ipc';
import type {
  CommandError,
  DiffBasis,
  DiffChunkSlice,
  DiffRequest,
  DiffResponse,
} from '$lib/ipc';
import type { ImagePreviewReleaser } from './imagePreviewModel';
import type { ShikiThemeMode } from './shiki.worker';
import {
  defaultDiffFetcher,
  defaultDiffReleasePreview,
  isSameSelectionTarget,
  makeHighlightContextKey,
  validateDiffResponse,
} from './diffViewerModel';
import type {
  DiffFetcher,
  DiffLoadRecoveryBinding,
  DiffLoadSettlement,
  DiffResponseValidationFailureReason,
  DiffResponseValidationResult,
  DiffSelectionTarget,
  DiffViewMode,
  DiffViewerController,
  DiffViewerControllerOptions,
  DiffViewerState,
  ExpectedDiffResponseContext,
} from './diffViewerModel';
import { createDiffPreviewHandleTracker } from './diffPreviewHandles';
import { createDiffHighlightScheduler } from './diffHighlightScheduler';
import { createDiffChunkExpander } from './diffChunkExpander';

/**
 * 创建 DiffViewer 状态与竞态控制核心实例：
 * - 管理 Staged/Unstaged 基准切换、Ignore Whitespace 开关、Unified/Split 视图切换；
 * - 为每次请求签发唯一 requestId 并执行严格版本/指纹/代际校验，丢弃一切迟到旧响应；
 * - 组合分片按需展开、Shiki 高亮调度与图片预览句柄单一释放所有权模块。
 */
export function createDiffViewerController(
  options: DiffViewerControllerOptions = {},
): DiffViewerController {
  const fetcher: DiffFetcher = options.fetcher ?? defaultDiffFetcher;
  const releasePreviewFn: ImagePreviewReleaser =
    options.releasePreview ?? defaultDiffReleasePreview;

  let target: DiffSelectionTarget | null = null;
  let basis: DiffBasis = options.initialBasis ?? 'Unstaged';
  let ignoreWhitespace = options.initialIgnoreWhitespace ?? false;
  let viewMode: DiffViewMode = options.initialViewMode ?? 'unified';
  let theme: ShikiThemeMode = options.initialTheme ?? 'light';

  let activeDiff: DiffResponse | null = null;
  let loading = false;
  let error: CommandError | null = null;
  let selectionGeneration = 1;
  let acceptedDiffGeneration = 0;
  let requestCounter = 0;
  let activePending: ExpectedDiffResponseContext | null = null;
  let activePendingRecoveryBinding: DiffLoadRecoveryBinding | null = null;
  let activeLoadPromise: Promise<DiffResponse | null> | null = null;
  let activeLoadSettlementPromise: Promise<DiffLoadSettlement> | null = null;
  let lastLoadSettlement: DiffLoadSettlement = {
    status: 'empty',
    requestId: null,
    acceptedDiffGeneration: null,
    diff: null,
    error: null,
    droppedReason: null,
    recoveryBinding: null,
  };
  let droppedStaleCount = 0;
  let lastDroppedReason: DiffResponseValidationFailureReason | null = null;
  let disposed = false;

  const listeners = new Set<(state: DiffViewerState) => void>();
  if (options.onChange) {
    listeners.add(options.onChange);
  }

  const previewHandles = createDiffPreviewHandleTracker(releasePreviewFn);

  const chunkExpander = createDiffChunkExpander({
    fetcher,
    isDisposed: () => disposed,
    getTarget: () => target,
    getActiveDiff: () => activeDiff,
    getSelectionGeneration: () => selectionGeneration,
    nextRequestCounter: () => {
      requestCounter += 1;
      return requestCounter;
    },
    releaseRejectedDiffHandles: (rejectedDiff) => {
      previewHandles.releaseRejectedDiffHandles(rejectedDiff, activeDiff);
    },
    onDroppedStale: (reason) => {
      droppedStaleCount += 1;
      lastDroppedReason = reason;
    },
    onChunkExpanded: (baseDiff, hunkIndex, chunkIndex, capturedGeneration) => {
      void highlightScheduler.scheduleHunkChunkHighlightCascade(
        baseDiff,
        hunkIndex,
        chunkIndex,
        capturedGeneration,
      );
    },
    onStateChange: () => {
      emitChange();
    },
  });

  const highlightScheduler = createDiffHighlightScheduler({
    externalShikiClient: options.shikiClient ?? null,
    isDisposed: () => disposed,
    getSelectionGeneration: () => selectionGeneration,
    getActiveDiff: () => activeDiff,
    getTheme: () => theme,
    getExpandedChunks: () => chunkExpander.getExpandedChunks(),
    onStateChange: () => {
      emitChange();
    },
  });

  function snapshotState(): DiffViewerState {
    const chunkSnapshot = chunkExpander.getSnapshot();
    const highlightSnapshot = highlightScheduler.getSnapshot();
    return {
      target: target ? { ...target } : null,
      basis,
      ignoreWhitespace,
      viewMode,
      theme,
      activeDiff,
      loading,
      error,
      activeRequestId: activePending?.requestId ?? null,
      selectionGeneration,
      acceptedDiffGeneration,
      activeRecoveryBinding: activePendingRecoveryBinding,
      droppedStaleCount,
      lastDroppedReason,
      expandedChunks: chunkSnapshot.expandedChunks,
      expandingChunkKeys: chunkSnapshot.expandingChunkKeys,
      chunkErrors: chunkSnapshot.chunkErrors,
      highlightedLines: highlightSnapshot.highlightedLines,
      highlightLanguage: highlightSnapshot.highlightLanguage,
      highlightPending: highlightSnapshot.highlightPending,
      releasedPreviewHandles: previewHandles.getReleasedPreviewHandles(),
    };
  }

  function emitChange(): void {
    const snap = snapshotState();
    for (const listener of listeners) {
      listener(snap);
    }
  }

  function resetContentCaches(nextContextKey: string | null): void {
    chunkExpander.reset();
    highlightScheduler.resetSession(
      nextContextKey,
      target !== null ? (target.displayPath ?? target.repoPath) : null,
    );
  }

  /** 作废当前选择/参数下的在途请求与已加载 Diff，并回收旧图片句柄 */
  function invalidateActiveSelection(): void {
    selectionGeneration += 1;
    activePending = null;
    activePendingRecoveryBinding = null;
    activeLoadPromise = null;
    activeLoadSettlementPromise = null;
    previewHandles.releaseReplacedDiffHandles(activeDiff, null);
    activeDiff = null;
    error = null;
    loading = false;
    lastLoadSettlement = {
      status: 'empty',
      requestId: null,
      acceptedDiffGeneration: null,
      diff: null,
      error: null,
      droppedReason: null,
      recoveryBinding: null,
    };
    resetContentCaches(null);
  }

  /** 读取当前控制器静态落定终态（无在途加载时使用，保留最近一次真实拒收/失败终态绝不伪装为 accepted，R3-P1-02） */
  function buildCurrentSettlement(): DiffLoadSettlement {
    if (disposed) {
      return {
        status: 'disposed',
        requestId: null,
        acceptedDiffGeneration: null,
        diff: null,
        error: null,
        droppedReason: null,
      };
    }
    if (error !== null) {
      return {
        status: 'error',
        requestId: lastLoadSettlement.requestId,
        acceptedDiffGeneration: null,
        diff: null,
        error,
        droppedReason: null,
      };
    }
    if (target === null && activeDiff === null) {
      return {
        status: 'empty',
        requestId: null,
        acceptedDiffGeneration: null,
        diff: null,
        error: null,
        droppedReason: null,
      };
    }
    if (
      lastLoadSettlement.status === 'dropped' ||
      lastLoadSettlement.status === 'error'
    ) {
      return lastLoadSettlement;
    }
    if (activeDiff !== null) {
      return {
        status: 'accepted',
        requestId: lastLoadSettlement.requestId ?? (activeDiff.requestId || null),
        acceptedDiffGeneration,
        diff: activeDiff,
        error: null,
        droppedReason: null,
        recoveryBinding: lastLoadSettlement.recoveryBinding ?? null,
      };
    }
    return {
      status: 'dropped',
      requestId: lastLoadSettlement.requestId,
      acceptedDiffGeneration: null,
      diff: null,
      error: null,
      droppedReason: lastDroppedReason,
      recoveryBinding: lastLoadSettlement.recoveryBinding ?? null,
    };
  }

  /** 等待当前及期间新发起的在途 Diff 加载真正落定（R2-P1-03 / R3-P1-02） */
  async function waitForActiveLoad(): Promise<DiffLoadSettlement> {
    while (!disposed && activeLoadSettlementPromise !== null) {
      const pending = activeLoadSettlementPromise;
      const settled = await pending;
      if (disposed) {
        return {
          status: 'disposed',
          requestId: null,
          acceptedDiffGeneration: null,
          diff: null,
          error: null,
          droppedReason: null,
        };
      }
      if (activeLoadSettlementPromise === null) {
        // 若该次加载已被更新的请求取代且当前仍无后续加载，则按当前实时落定终态裁决
        if (settled.status === 'superseded') {
          return buildCurrentSettlement();
        }
        return settled;
      }
    }
    return buildCurrentSettlement();
  }

  /** 发起一次新 Diff 加载并返回本次请求的真实落定终态（含 requestId、恢复绑定、终态类型与拒收原因，R3-P1-02 / R3-P1-03 / R6-P1-03） */
  async function loadDiffWithSettlement(loadOptions?: {
    readonly recoveryBinding?: DiffLoadRecoveryBinding | null;
  }): Promise<DiffLoadSettlement> {
    const recoveryBinding: DiffLoadRecoveryBinding | null =
      loadOptions?.recoveryBinding != null
        ? Object.freeze({ ...loadOptions.recoveryBinding })
        : null;
    if (disposed || target === null) {
      previewHandles.releaseReplacedDiffHandles(activeDiff, null);
      activeDiff = null;
      loading = false;
      error = null;
      activePending = null;
      activePendingRecoveryBinding = null;
      activeLoadPromise = null;
      activeLoadSettlementPromise = null;
      const terminal: DiffLoadSettlement = {
        status: disposed ? 'disposed' : 'empty',
        requestId: null,
        acceptedDiffGeneration: null,
        diff: null,
        error: null,
        droppedReason: null,
        recoveryBinding,
      };
      lastLoadSettlement = terminal;
      emitChange();
      return terminal;
    }

    const capturedGeneration = selectionGeneration;
    requestCounter += 1;
    const requestId = `diff-req-${capturedGeneration}-${requestCounter}`;
    const expected: ExpectedDiffResponseContext = {
      repoId: target.repoId,
      repoPath: target.repoPath,
      basis,
      ignoreWhitespace,
      stateVersion: target.stateVersion,
      indexVersion: target.indexVersion,
      requestId,
      hunkIndex: null,
      chunkIndex: 0,
      expectedSourceFingerprint: null,
    };
    activePending = expected;
    activePendingRecoveryBinding = recoveryBinding;
    loading = true;
    error = null;

    const requestPayload: DiffRequest = {
      repoId: expected.repoId,
      repoPath: expected.repoPath,
      basis: expected.basis,
      ignoreWhitespace: expected.ignoreWhitespace,
      stateVersion: expected.stateVersion,
      indexVersion: expected.indexVersion,
      requestId: expected.requestId,
    };

    let settlementPromise: Promise<DiffLoadSettlement> | null = null;
    let loadPromise: Promise<DiffResponse | null> | null = null;
    settlementPromise = (async (): Promise<DiffLoadSettlement> => {
      try {
        const response = await fetcher(requestPayload);

        // 竞态检查 1：期间发生了切文件/切基准/切版本/卸载或新请求已覆盖，立刻释放迟到响应双侧句柄
        if (
          disposed ||
          capturedGeneration !== selectionGeneration ||
          activePending === null ||
          activePending.requestId !== requestId
        ) {
          previewHandles.releaseRejectedDiffHandles(response, activeDiff);
          droppedStaleCount += 1;
          lastDroppedReason = 'request_id_mismatch';
          emitChange();
          return {
            status: disposed ? 'disposed' : 'superseded',
            requestId,
            acceptedDiffGeneration: null,
            diff: null,
            error: null,
            droppedReason: 'request_id_mismatch',
            recoveryBinding,
          };
        }

        // 竞态检查 2：响应字段与当前选中目标/请求上下文严格一致，否则释放该响应携带句柄后拒收并记录真实 dropped 终态（R3-P1-02）
        const validation = validateDiffResponse(response, expected);
        if (!validation.valid) {
          previewHandles.releaseRejectedDiffHandles(response, activeDiff);
          droppedStaleCount += 1;
          lastDroppedReason = validation.reason;
          loading = false;
          if (activePending?.requestId === requestId) {
            activePending = null;
            activePendingRecoveryBinding = null;
          }
          const droppedSettlement: DiffLoadSettlement = {
            status: 'dropped',
            requestId,
            acceptedDiffGeneration: null,
            diff: null,
            error: null,
            droppedReason: validation.reason,
            recoveryBinding,
          };
          lastLoadSettlement = droppedSettlement;
          emitChange();
          return droppedSettlement;
        }

        previewHandles.releaseReplacedDiffHandles(activeDiff, response);
        activeDiff = response;
        acceptedDiffGeneration += 1;
        const nextAcceptedGen = acceptedDiffGeneration;
        previewHandles.trackAcceptedDiffHandles(response);
        loading = false;
        error = null;
        if (activePending?.requestId === requestId) {
          activePending = null;
          activePendingRecoveryBinding = null;
        }
        const acceptedSettlement: DiffLoadSettlement = {
          status: 'accepted',
          requestId,
          acceptedDiffGeneration: nextAcceptedGen,
          diff: response,
          error: null,
          droppedReason: null,
          recoveryBinding,
        };
        lastLoadSettlement = acceptedSettlement;
        resetContentCaches(makeHighlightContextKey(response, theme));
        emitChange();

        if (response.kind === 'Text' && !response.summaryOnly && response.lines.length > 0) {
          void highlightScheduler.scheduleFullDiffHighlight(response, capturedGeneration);
        }

        return acceptedSettlement;
      } catch (err) {
        if (
          disposed ||
          capturedGeneration !== selectionGeneration ||
          activePending === null ||
          activePending.requestId !== requestId
        ) {
          droppedStaleCount += 1;
          lastDroppedReason = 'request_id_mismatch';
          emitChange();
          return {
            status: disposed ? 'disposed' : 'superseded',
            requestId,
            acceptedDiffGeneration: null,
            diff: null,
            error: null,
            droppedReason: 'request_id_mismatch',
            recoveryBinding,
          };
        }
        loading = false;
        error = normalizeCommandError(err);
        if (activePending?.requestId === requestId) {
          activePending = null;
          activePendingRecoveryBinding = null;
        }
        const errorSettlement: DiffLoadSettlement = {
          status: 'error',
          requestId,
          acceptedDiffGeneration: null,
          diff: null,
          error,
          droppedReason: null,
          recoveryBinding,
        };
        lastLoadSettlement = errorSettlement;
        emitChange();
        return errorSettlement;
      } finally {
        if (activeLoadPromise === loadPromise) {
          activeLoadPromise = null;
        }
        if (activeLoadSettlementPromise === settlementPromise) {
          activeLoadSettlementPromise = null;
        }
      }
    })();

    loadPromise = settlementPromise.then((settled) =>
      settled.status === 'accepted' ? settled.diff : null,
    );
    activeLoadSettlementPromise = settlementPromise;
    activeLoadPromise = loadPromise;
    emitChange();
    return await settlementPromise;
  }

  async function loadDiff(): Promise<DiffResponse | null> {
    const settled = await loadDiffWithSettlement();
    return settled.status === 'accepted' ? settled.diff : null;
  }

  async function setTarget(
    nextTarget: DiffSelectionTarget | null,
    setOptions: { basis?: DiffBasis; ignoreWhitespace?: boolean; autoFetch?: boolean } = {},
  ): Promise<DiffResponse | null> {
    const nextBasis = setOptions.basis ?? basis;
    const nextIgnoreWhitespace = setOptions.ignoreWhitespace ?? ignoreWhitespace;
    const sameParams = basis === nextBasis && ignoreWhitespace === nextIgnoreWhitespace;

    // 1. 空目标幂等去重：避免对 null 目标反复触发 generation 变更与多余状态广播
    if (
      nextTarget === null &&
      target === null &&
      sameParams &&
      activeDiff === null &&
      !loading &&
      error === null &&
      activePending === null &&
      activeLoadPromise === null
    ) {
      return null;
    }

    const sameTarget =
      target !== null &&
      nextTarget !== null &&
      sameParams &&
      isSameSelectionTarget(target, nextTarget);

    // 2. 已有同目标有效 Diff 时直接幂等返回
    if (sameTarget && activeDiff !== null) {
      return activeDiff;
    }

    // 3. 首个同目标请求仍在 pending（activeDiff === null）期间复用在途 Promise，严禁作废重发（P0-01）；
    //    若调用方因恢复确认显式指定 autoFetch: false 且当前在途为未绑定恢复批次的建锁前普通请求，则作废旧普通请求避免误复用（R6-P1-03）
    if (
      sameTarget &&
      loading &&
      activeLoadPromise !== null &&
      activePending !== null &&
      !(setOptions.autoFetch === false && activePendingRecoveryBinding === null) &&
      activePending.repoId === nextTarget.repoId &&
      activePending.repoPath === nextTarget.repoPath &&
      activePending.basis === nextBasis &&
      activePending.ignoreWhitespace === nextIgnoreWhitespace &&
      activePending.stateVersion === nextTarget.stateVersion &&
      activePending.indexVersion === nextTarget.indexVersion
    ) {
      return await activeLoadPromise;
    }

    if (sameTarget && setOptions.autoFetch === false && !loading) {
      return activeDiff;
    }

    target = nextTarget ? { ...nextTarget } : null;
    basis = nextBasis;
    ignoreWhitespace = nextIgnoreWhitespace;
    invalidateActiveSelection();
    emitChange();

    if (target === null || setOptions.autoFetch === false) {
      return null;
    }
    return await loadDiff();
  }

  async function setBasis(nextBasis: DiffBasis): Promise<DiffResponse | null> {
    if (basis === nextBasis) {
      return activeLoadPromise !== null ? await activeLoadPromise : activeDiff;
    }
    basis = nextBasis;
    invalidateActiveSelection();
    emitChange();

    if (target === null) {
      return null;
    }
    return await loadDiff();
  }

  async function setIgnoreWhitespace(nextValue: boolean): Promise<DiffResponse | null> {
    if (ignoreWhitespace === nextValue) {
      return activeLoadPromise !== null ? await activeLoadPromise : activeDiff;
    }
    ignoreWhitespace = nextValue;
    invalidateActiveSelection();
    emitChange();

    if (target === null) {
      return null;
    }
    return await loadDiff();
  }

  function setViewMode(nextMode: DiffViewMode): void {
    if (viewMode === nextMode) {
      return;
    }
    viewMode = nextMode;
    emitChange();
  }

  async function setTheme(nextTheme: ShikiThemeMode): Promise<void> {
    if (theme === nextTheme) {
      return;
    }
    theme = nextTheme;
    await highlightScheduler.rehighlightForTheme(activeDiff, theme, selectionGeneration);
  }

  function expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null> {
    return chunkExpander.expandChunk(slice);
  }

  function applyExternalResponse(
    response: DiffResponse,
    expectedOverride?: Partial<ExpectedDiffResponseContext>,
  ): DiffResponseValidationResult {
    const baseExpected: ExpectedDiffResponseContext | null =
      activePending !== null
        ? { ...activePending, ...expectedOverride }
        : target !== null
          ? {
              repoId: target.repoId,
              repoPath: target.repoPath,
              basis,
              ignoreWhitespace,
              stateVersion: target.stateVersion,
              indexVersion: target.indexVersion,
              requestId: expectedOverride?.requestId ?? '',
              hunkIndex: expectedOverride?.hunkIndex ?? null,
              chunkIndex: expectedOverride?.chunkIndex ?? 0,
              expectedSourceFingerprint:
                expectedOverride?.expectedSourceFingerprint ??
                activeDiff?.sourceFingerprint ??
                null,
            }
          : null;

    const validation = validateDiffResponse(response, baseExpected);
    if (!validation.valid) {
      previewHandles.releaseRejectedDiffHandles(response, activeDiff);
      droppedStaleCount += 1;
      lastDroppedReason = validation.reason;
      emitChange();
      return validation;
    }

    previewHandles.releaseReplacedDiffHandles(activeDiff, response);
    activeDiff = response;
    acceptedDiffGeneration += 1;
    const nextAcceptedGen = acceptedDiffGeneration;
    previewHandles.trackAcceptedDiffHandles(response);
    loading = false;
    error = null;
    lastLoadSettlement = {
      status: 'accepted',
      requestId: response.requestId || null,
      acceptedDiffGeneration: nextAcceptedGen,
      diff: response,
      error: null,
      droppedReason: null,
      recoveryBinding: null,
    };
    resetContentCaches(makeHighlightContextKey(response, theme));
    emitChange();
    return validation;
  }

  function subscribe(listener: (state: DiffViewerState) => void): () => void {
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
    selectionGeneration += 1;
    activePending = null;
    activePendingRecoveryBinding = null;
    activeLoadPromise = null;
    activeLoadSettlementPromise = null;
    previewHandles.releaseAllUnclaimedHandles(activeDiff);
    activeDiff = null;
    listeners.clear();
    highlightScheduler.dispose();
  }

  return {
    getState: snapshotState,
    subscribe,
    setTarget,
    setBasis,
    setIgnoreWhitespace,
    setViewMode,
    setTheme,
    loadDiff,
    loadDiffWithSettlement,
    getLastLoadSettlement: buildCurrentSettlement,
    waitForActiveLoad,
    expandChunk,
    applyExternalResponse,
    markPreviewHandlesHandedOff: previewHandles.markPreviewHandlesHandedOff,
    releasePreviewHandle: previewHandles.releasePreviewHandle,
    waitForHighlight: highlightScheduler.waitForHighlight,
    dispose,
  };
}
