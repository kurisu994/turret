import { normalizeCommandError } from '$lib/ipc';
import type { CommandError, DiffBasis, DiffChunkSlice, DiffLine, DiffRequest, DiffResponse } from '$lib/ipc';
import type { ImagePreviewReleaser } from './imagePreviewModel';
import { PLAIN_TEXT_LANGUAGE, createShikiHighlightClient, resolveLanguageFromPath } from './shiki.worker';
import type { HighlightedToken, ShikiHighlightClient, ShikiThemeMode } from './shiki.worker';
import { makeChunkKey } from './unifiedDiffFormat';
import {
  extractDiffPreviewHandles,
  defaultDiffReleasePreview,
  defaultDiffFetcher,
  validateDiffResponse,
  makeHighlightContextKey,
  buildHighlightInputsForLines,
  groupLinesByHunk,
  isSameSelectionTarget,
} from './diffViewerModel';
import type {
  DiffViewMode,
  DiffFetcher,
  DiffSelectionTarget,
  DiffResponseValidationFailureReason,
  DiffResponseValidationResult,
  ExpectedDiffResponseContext,
  DiffViewerState,
  DiffViewerControllerOptions,
  DiffViewerController,
} from './diffViewerModel';

/**
 * 创建 DiffViewer 状态与竞态控制核心实例：
 * - 管理 Staged/Unstaged 基准切换、Ignore Whitespace 开关、Unified/Split 视图切换；
 * - 为每次请求签发唯一 requestId 并执行严格版本/指纹/代际校验，丢弃一切迟到旧响应；
 * - 调度 Shiki 高亮并在切文件或切基准时取消旧高亮防串色。
 */
export function createDiffViewerController(
  options: DiffViewerControllerOptions = {},
): DiffViewerController {
  const fetcher: DiffFetcher = options.fetcher ?? defaultDiffFetcher;
  const releasePreviewFn: ImagePreviewReleaser =
    options.releasePreview ?? defaultDiffReleasePreview;
  const externalShikiClient = options.shikiClient ?? null;
  let ownedShikiClient: ShikiHighlightClient | null = null;

  let target: DiffSelectionTarget | null = null;
  let basis: DiffBasis = options.initialBasis ?? 'Unstaged';
  let ignoreWhitespace = options.initialIgnoreWhitespace ?? false;
  let viewMode: DiffViewMode = options.initialViewMode ?? 'unified';
  let theme: ShikiThemeMode = options.initialTheme ?? 'light';

  let activeDiff: DiffResponse | null = null;
  let loading = false;
  let error: CommandError | null = null;
  let selectionGeneration = 1;
  let requestCounter = 0;
  let activePending: ExpectedDiffResponseContext | null = null;
  let activeLoadPromise: Promise<DiffResponse | null> | null = null;
  let droppedStaleCount = 0;
  let lastDroppedReason: DiffResponseValidationFailureReason | null = null;

  // P1-03：图片预览句柄单一释放所有权表（防止迟到/被替换/卸载时泄漏，亦杜绝重复释放同一句柄）
  interface OwnedPreviewHandleRecord {
    handle: string;
    repoId: string;
    handedOff: boolean;
  }
  const ownedPreviewHandles = new Map<string, OwnedPreviewHandleRecord>();
  const releasedPreviewHandleSet = new Set<string>();
  const releasedPreviewHandles: string[] = [];

  let expandedChunks = new Map<string, readonly DiffLine[]>();
  let expandingChunkKeys = new Set<string>();
  let chunkErrors = new Map<string, CommandError>();

  let highlightedLines = new Map<string, readonly HighlightedToken[]>();
  let highlightLanguage: string = PLAIN_TEXT_LANGUAGE;
  let highlightPending = false;
  let activeHighlightTasks = 0;
  let highlightSessionEpoch = 0;
  let readyHighlightCheckpoints = new Set<string>();
  let hunkHighlightSeqs = new Map<number, number>();
  let hunkHighlightChains = new Map<number, Promise<void>>();
  const pendingHighlightPromises = new Set<Promise<void>>();
  let disposed = false;

  const listeners = new Set<(state: DiffViewerState) => void>();
  if (options.onChange) {
    listeners.add(options.onChange);
  }

  /** 经去重集合保护后单次释放指定图片预览句柄，确保同一句柄绝不被重复释放 */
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

  /** 登记被接纳为 activeDiff 的响应句柄，默认归本控制器持有（未移交） */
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

  /** 释放一切迟到/失配/校验失败/卸载后到达的被拒收响应所携带的双侧图片句柄 */
  function releaseRejectedDiffHandles(rejectedDiff: DiffResponse): void {
    const activeKeepSet = new Set<string>(extractDiffPreviewHandles(activeDiff));
    const handles = extractDiffPreviewHandles(rejectedDiff);
    for (const handle of handles) {
      if (activeKeepSet.has(handle)) {
        continue;
      }
      void releasePreviewHandle(handle, { repoId: rejectedDiff.repoId });
    }
  }

  /** 切文件、切基准或新响应替换旧响应时，释放旧响应中所有尚未移交给独立 imageSlot 的句柄 */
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

  /** 标记某 DiffResponse 的预览句柄已移交给外部 imageSlot 内 ImageDiff 独立管理释放 */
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

  /** 卸载时释放所有本控制器仍持有且未移交给外部 imageSlot 的句柄 */
  function releaseAllUnclaimedHandles(): void {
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

  function getShikiClient(): ShikiHighlightClient {
    if (externalShikiClient !== null) {
      return externalShikiClient;
    }
    if (ownedShikiClient === null) {
      ownedShikiClient = createShikiHighlightClient();
    }
    return ownedShikiClient;
  }

  function snapshotState(): DiffViewerState {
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
      droppedStaleCount,
      lastDroppedReason,
      expandedChunks: new Map(expandedChunks),
      expandingChunkKeys: new Set(expandingChunkKeys),
      chunkErrors: new Map(chunkErrors),
      highlightedLines: new Map(highlightedLines),
      highlightLanguage,
      highlightPending,
      releasedPreviewHandles: [...releasedPreviewHandles],
    };
  }

  function emitChange(): void {
    const snap = snapshotState();
    for (const listener of listeners) {
      listener(snap);
    }
  }

  function trackHighlightPromise(task: Promise<void>): Promise<void> {
    pendingHighlightPromises.add(task);
    void task.finally(() => {
      pendingHighlightPromises.delete(task);
    });
    return task;
  }

  async function waitForHighlight(): Promise<void> {
    while (pendingHighlightPromises.size > 0) {
      await Promise.allSettled([...pendingHighlightPromises]);
    }
  }

  function resetContentCaches(nextContextKey: string | null): void {
    expandedChunks = new Map();
    expandingChunkKeys = new Set();
    chunkErrors = new Map();
    highlightedLines = new Map();
    activeHighlightTasks = 0;
    highlightPending = false;
    highlightSessionEpoch += 1;
    readyHighlightCheckpoints = new Set();
    hunkHighlightSeqs = new Map();
    hunkHighlightChains = new Map();
    highlightLanguage =
      target !== null
        ? resolveLanguageFromPath(target.displayPath ?? target.repoPath)
        : PLAIN_TEXT_LANGUAGE;

    const client = externalShikiClient ?? ownedShikiClient;
    if (client !== null) {
      client.beginFileSession(nextContextKey);
    }
  }

  async function scheduleHighlightBatch(params: {
    diff: DiffResponse;
    lines: readonly DiffLine[];
    chunkIndex: number;
    capturedGeneration: number;
    capturedHighlightEpoch: number;
    capturedTheme: ShikiThemeMode;
    hunkIndex?: number;
    capturedHunkSeq?: number;
    resumeFromCheckpoint?: string | null;
    saveCheckpoint?: string | null;
    resetGrammarState?: boolean;
  }): Promise<boolean> {
    if (disposed || params.diff.kind !== 'Text' || params.lines.length === 0) {
      return false;
    }

    const client = getShikiClient();
    const contextKey = makeHighlightContextKey(params.diff, params.capturedTheme);
    const inputs = buildHighlightInputsForLines(params.lines, params.chunkIndex);
    if (inputs.length === 0) {
      return false;
    }

    activeHighlightTasks += 1;
    highlightPending = true;
    highlightLanguage = resolveLanguageFromPath(params.diff.displayPath || params.diff.repoPath);
    emitChange();

    try {
      const outcome = await client.highlightLines({
        contextKey,
        filePath: params.diff.displayPath || params.diff.repoPath,
        theme: params.capturedTheme,
        lines: inputs,
        resumeFromCheckpoint: params.resumeFromCheckpoint,
        saveCheckpoint: params.saveCheckpoint,
        resetGrammarState: params.resetGrammarState,
      });

      // 切文件、切基准、切主题、源指纹变更或同 Hunk 已有更新重算批次时，严禁将旧高亮结果写回视图
      if (
        disposed ||
        params.capturedGeneration !== selectionGeneration ||
        params.capturedHighlightEpoch !== highlightSessionEpoch ||
        params.capturedTheme !== theme ||
        (params.hunkIndex !== undefined &&
          params.capturedHunkSeq !== undefined &&
          hunkHighlightSeqs.get(params.hunkIndex) !== params.capturedHunkSeq) ||
        activeDiff === null ||
        activeDiff.sourceFingerprint !== params.diff.sourceFingerprint ||
        activeDiff.repoId !== params.diff.repoId ||
        activeDiff.repoPath !== params.diff.repoPath ||
        activeDiff.basis !== params.diff.basis ||
        activeDiff.ignoreWhitespace !== params.diff.ignoreWhitespace
      ) {
        return false;
      }

      if (outcome.status === 'ok') {
        const nextMap = new Map(highlightedLines);
        for (const [lineKey, tokens] of Object.entries(outcome.result.lines)) {
          nextMap.set(lineKey, tokens);
        }
        highlightedLines = nextMap;
        highlightLanguage = outcome.result.language;
        if (typeof params.saveCheckpoint === 'string' && params.saveCheckpoint.length > 0) {
          readyHighlightCheckpoints.add(params.saveCheckpoint);
        }
        return true;
      }
      return false;
    } finally {
      if (
        !disposed &&
        params.capturedGeneration === selectionGeneration &&
        params.capturedHighlightEpoch === highlightSessionEpoch
      ) {
        activeHighlightTasks = Math.max(0, activeHighlightTasks - 1);
        highlightPending = activeHighlightTasks > 0;
        emitChange();
      }
    }
  }

  /** 普通 Diff 按 Hunk 彻底隔离语法状态，禁止前一个 Hunk 的未闭合注释/字符串串色到下一 Hunk（P1-13） */
  async function scheduleFullDiffHighlight(
    diff: DiffResponse,
    capturedGeneration: number,
  ): Promise<void> {
    const capturedHighlightEpoch = highlightSessionEpoch;
    const capturedTheme = theme;
    const groups = groupLinesByHunk(diff);

    for (const group of groups) {
      if (
        disposed ||
        capturedGeneration !== selectionGeneration ||
        capturedHighlightEpoch !== highlightSessionEpoch
      ) {
        return;
      }
      const nextSeq = (hunkHighlightSeqs.get(group.hunkIndex) ?? 0) + 1;
      hunkHighlightSeqs.set(group.hunkIndex, nextSeq);
      await scheduleHighlightBatch({
        diff,
        lines: group.lines,
        chunkIndex: group.chunkIndex,
        capturedGeneration,
        capturedHighlightEpoch,
        capturedTheme,
        hunkIndex: group.hunkIndex,
        capturedHunkSeq: nextSeq,
        resumeFromCheckpoint: null,
        saveCheckpoint: makeChunkKey(group.hunkIndex, group.chunkIndex),
        resetGrammarState: false,
      });
    }
  }

  /**
   * 摘要分片按 Hunk 串行高亮并自动级联重算受影响后片（P1-13）：
   * 逆序展开（如先 0:1 后 0:0，或先 0:2 再 0:0/0:1）在前序分片状态就绪后自动按序重算后续已展开分片，
   * 确保高亮结果与顺序展开完全一致，同时按 Hunk 序列号阻断过期旧帧回写。
   */
  function scheduleHunkChunkHighlightCascade(
    diff: DiffResponse,
    hunkIndex: number,
    loadedChunkIndex: number,
    capturedGeneration: number,
  ): Promise<void> {
    const capturedHighlightEpoch = highlightSessionEpoch;
    const capturedTheme = theme;

    let startChunkIndex = loadedChunkIndex;
    while (
      startChunkIndex > 0 &&
      expandedChunks.has(makeChunkKey(hunkIndex, startChunkIndex - 1)) &&
      !readyHighlightCheckpoints.has(makeChunkKey(hunkIndex, startChunkIndex - 1))
    ) {
      startChunkIndex -= 1;
    }

    let endChunkIndex = loadedChunkIndex;
    while (expandedChunks.has(makeChunkKey(hunkIndex, endChunkIndex + 1))) {
      endChunkIndex += 1;
    }

    const nextSeq = (hunkHighlightSeqs.get(hunkIndex) ?? 0) + 1;
    hunkHighlightSeqs.set(hunkIndex, nextSeq);

    for (let idx = startChunkIndex; idx <= endChunkIndex; idx += 1) {
      readyHighlightCheckpoints.delete(makeChunkKey(hunkIndex, idx));
    }

    const previousChain = hunkHighlightChains.get(hunkIndex) ?? Promise.resolve();
    const task = previousChain
      .catch(() => undefined)
      .then(async () => {
        for (let idx = startChunkIndex; idx <= endChunkIndex; idx += 1) {
          if (
            disposed ||
            capturedGeneration !== selectionGeneration ||
            capturedHighlightEpoch !== highlightSessionEpoch ||
            hunkHighlightSeqs.get(hunkIndex) !== nextSeq
          ) {
            return;
          }
          const currentChunkKey = makeChunkKey(hunkIndex, idx);
          const lines = expandedChunks.get(currentChunkKey);
          if (!lines || lines.length === 0) {
            continue;
          }
          const prevCheckpoint = idx > 0 ? makeChunkKey(hunkIndex, idx - 1) : null;
          await scheduleHighlightBatch({
            diff,
            lines,
            chunkIndex: idx,
            capturedGeneration,
            capturedHighlightEpoch,
            capturedTheme,
            hunkIndex,
            capturedHunkSeq: nextSeq,
            resumeFromCheckpoint: prevCheckpoint,
            saveCheckpoint: currentChunkKey,
            resetGrammarState: false,
          });
        }
      });

    hunkHighlightChains.set(hunkIndex, task);
    return trackHighlightPromise(task);
  }

  async function loadDiff(): Promise<DiffResponse | null> {
    if (disposed || target === null) {
      releaseReplacedDiffHandles(activeDiff, null);
      activeDiff = null;
      loading = false;
      error = null;
      activePending = null;
      activeLoadPromise = null;
      emitChange();
      return null;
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

    let loadPromise: Promise<DiffResponse | null> | null = null;
    loadPromise = (async (): Promise<DiffResponse | null> => {
      try {
        const response = await fetcher(requestPayload);

        // 竞态检查 1：期间发生了切文件/切基准/切版本/卸载或新请求已覆盖，必须立刻释放迟到响应双侧句柄
        if (
          disposed ||
          capturedGeneration !== selectionGeneration ||
          activePending === null ||
          activePending.requestId !== requestId
        ) {
          releaseRejectedDiffHandles(response);
          droppedStaleCount += 1;
          lastDroppedReason = 'request_id_mismatch';
          emitChange();
          return null;
        }

        // 竞态检查 2：响应自身字段与当前选中目标/请求上下文严格一致，否则释放该响应携带句柄后拒收
        const validation = validateDiffResponse(response, expected);
        if (!validation.valid) {
          releaseRejectedDiffHandles(response);
          droppedStaleCount += 1;
          lastDroppedReason = validation.reason;
          loading = false;
          emitChange();
          return null;
        }

        releaseReplacedDiffHandles(activeDiff, response);
        activeDiff = response;
        trackAcceptedDiffHandles(response);
        loading = false;
        error = null;
        resetContentCaches(makeHighlightContextKey(response, theme));
        emitChange();

        if (response.kind === 'Text' && !response.summaryOnly && response.lines.length > 0) {
          void trackHighlightPromise(scheduleFullDiffHighlight(response, capturedGeneration));
        }

        return response;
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
          return null;
        }
        loading = false;
        error = normalizeCommandError(err);
        emitChange();
        return null;
      } finally {
        if (activeLoadPromise === loadPromise) {
          activeLoadPromise = null;
        }
      }
    })();

    activeLoadPromise = loadPromise;
    emitChange();
    return await loadPromise;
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

    // 3. 首个同目标请求仍在 pending（activeDiff === null）期间复用在途 Promise，严禁作废重发（P0-01）
    if (
      sameTarget &&
      loading &&
      activeLoadPromise !== null &&
      activePending !== null &&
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

    selectionGeneration += 1;
    target = nextTarget ? { ...nextTarget } : null;
    basis = nextBasis;
    ignoreWhitespace = nextIgnoreWhitespace;
    activePending = null;
    activeLoadPromise = null;
    releaseReplacedDiffHandles(activeDiff, null);
    activeDiff = null;
    error = null;
    loading = false;
    resetContentCaches(null);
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
    selectionGeneration += 1;
    basis = nextBasis;
    activePending = null;
    activeLoadPromise = null;
    releaseReplacedDiffHandles(activeDiff, null);
    activeDiff = null;
    error = null;
    loading = false;
    resetContentCaches(null);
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
    selectionGeneration += 1;
    ignoreWhitespace = nextValue;
    activePending = null;
    activeLoadPromise = null;
    releaseReplacedDiffHandles(activeDiff, null);
    activeDiff = null;
    error = null;
    loading = false;
    resetContentCaches(null);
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
    highlightedLines = new Map();
    activeHighlightTasks = 0;
    highlightPending = false;
    highlightSessionEpoch += 1;
    readyHighlightCheckpoints = new Set();
    hunkHighlightSeqs = new Map();
    hunkHighlightChains = new Map();
    const currentDiff = activeDiff;
    const capturedGeneration = selectionGeneration;
    const capturedHighlightEpoch = highlightSessionEpoch;
    const capturedTheme = theme;

    if (currentDiff === null || currentDiff.kind !== 'Text') {
      emitChange();
      return;
    }

    const client = externalShikiClient ?? ownedShikiClient;
    if (client !== null) {
      client.beginFileSession(makeHighlightContextKey(currentDiff, theme));
    }
    emitChange();

    if (!currentDiff.summaryOnly && currentDiff.lines.length > 0) {
      await trackHighlightPromise(scheduleFullDiffHighlight(currentDiff, capturedGeneration));
      return;
    }

    // 摘要模式下按 Hunk 与分片升序重算已展开分片的高亮并隔离跨 Hunk 语法状态
    const orderedSlices = [...currentDiff.chunks].sort((a, b) =>
      a.hunkIndex !== b.hunkIndex ? a.hunkIndex - b.hunkIndex : a.chunkIndex - b.chunkIndex,
    );
    for (const slice of orderedSlices) {
      if (
        disposed ||
        capturedGeneration !== selectionGeneration ||
        capturedHighlightEpoch !== highlightSessionEpoch
      ) {
        return;
      }
      const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
      const lines = expandedChunks.get(chunkKey);
      if (!lines || lines.length === 0) {
        continue;
      }
      const nextSeq = (hunkHighlightSeqs.get(slice.hunkIndex) ?? 0) + 1;
      hunkHighlightSeqs.set(slice.hunkIndex, nextSeq);
      const prevCheckpoint =
        slice.chunkIndex > 0 ? makeChunkKey(slice.hunkIndex, slice.chunkIndex - 1) : null;
      await scheduleHighlightBatch({
        diff: currentDiff,
        lines,
        chunkIndex: slice.chunkIndex,
        capturedGeneration,
        capturedHighlightEpoch,
        capturedTheme,
        hunkIndex: slice.hunkIndex,
        capturedHunkSeq: nextSeq,
        resumeFromCheckpoint: prevCheckpoint,
        saveCheckpoint: chunkKey,
        resetGrammarState: false,
      });
    }
  }

  async function expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null> {
    if (disposed || target === null || activeDiff === null) {
      return null;
    }

    const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
    if (expandedChunks.has(chunkKey) || expandingChunkKeys.has(chunkKey)) {
      return null;
    }

    const capturedGeneration = selectionGeneration;
    const capturedBaseDiff = activeDiff;
    requestCounter += 1;
    const requestId = `diff-chunk-${capturedGeneration}-${requestCounter}`;

    const expected: ExpectedDiffResponseContext = {
      repoId: capturedBaseDiff.repoId,
      repoPath: capturedBaseDiff.repoPath,
      basis: capturedBaseDiff.basis,
      ignoreWhitespace: capturedBaseDiff.ignoreWhitespace,
      stateVersion: capturedBaseDiff.stateVersion,
      indexVersion: capturedBaseDiff.indexVersion,
      requestId,
      hunkIndex: slice.hunkIndex,
      chunkIndex: slice.chunkIndex,
      expectedSourceFingerprint: capturedBaseDiff.sourceFingerprint,
    };

    const nextExpanding = new Set(expandingChunkKeys);
    nextExpanding.add(chunkKey);
    expandingChunkKeys = nextExpanding;

    const nextErrors = new Map(chunkErrors);
    nextErrors.delete(chunkKey);
    chunkErrors = nextErrors;
    emitChange();

    const requestPayload: DiffRequest = {
      repoId: expected.repoId,
      repoPath: expected.repoPath,
      basis: expected.basis,
      ignoreWhitespace: expected.ignoreWhitespace,
      stateVersion: expected.stateVersion,
      indexVersion: expected.indexVersion,
      requestId: expected.requestId,
      hunkIndex: slice.hunkIndex,
      chunkIndex: slice.chunkIndex,
    };

    try {
      const response = await fetcher(requestPayload);

      if (
        disposed ||
        capturedGeneration !== selectionGeneration ||
        activeDiff === null ||
        activeDiff.sourceFingerprint !== capturedBaseDiff.sourceFingerprint
      ) {
        releaseRejectedDiffHandles(response);
        droppedStaleCount += 1;
        lastDroppedReason = 'source_fingerprint_mismatch';
        emitChange();
        return null;
      }

      const validation = validateDiffResponse(response, expected);
      if (!validation.valid) {
        releaseRejectedDiffHandles(response);
        droppedStaleCount += 1;
        lastDroppedReason = validation.reason;
        const cleanedExpanding = new Set(expandingChunkKeys);
        cleanedExpanding.delete(chunkKey);
        expandingChunkKeys = cleanedExpanding;
        emitChange();
        return null;
      }

      const nextExpanded = new Map(expandedChunks);
      nextExpanded.set(chunkKey, response.lines);
      expandedChunks = nextExpanded;

      const cleanedExpanding = new Set(expandingChunkKeys);
      cleanedExpanding.delete(chunkKey);
      expandingChunkKeys = cleanedExpanding;
      emitChange();

      if (response.kind === 'Text' && response.lines.length > 0) {
        void scheduleHunkChunkHighlightCascade(
          capturedBaseDiff,
          slice.hunkIndex,
          slice.chunkIndex,
          capturedGeneration,
        );
      }

      return response;
    } catch (err) {
      if (disposed || capturedGeneration !== selectionGeneration) {
        droppedStaleCount += 1;
        lastDroppedReason = 'request_id_mismatch';
        emitChange();
        return null;
      }

      const cleanedExpanding = new Set(expandingChunkKeys);
      cleanedExpanding.delete(chunkKey);
      expandingChunkKeys = cleanedExpanding;

      const updatedErrors = new Map(chunkErrors);
      updatedErrors.set(chunkKey, normalizeCommandError(err));
      chunkErrors = updatedErrors;
      emitChange();
      return null;
    }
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
      releaseRejectedDiffHandles(response);
      droppedStaleCount += 1;
      lastDroppedReason = validation.reason;
      emitChange();
      return validation;
    }

    releaseReplacedDiffHandles(activeDiff, response);
    activeDiff = response;
    trackAcceptedDiffHandles(response);
    loading = false;
    error = null;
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
    highlightSessionEpoch += 1;
    activePending = null;
    activeLoadPromise = null;
    releaseAllUnclaimedHandles();
    activeDiff = null;
    listeners.clear();
    if (ownedShikiClient !== null) {
      ownedShikiClient.dispose();
      ownedShikiClient = null;
    }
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
    expandChunk,
    applyExternalResponse,
    markPreviewHandlesHandedOff,
    releasePreviewHandle,
    waitForHighlight,
    dispose,
  };
}
