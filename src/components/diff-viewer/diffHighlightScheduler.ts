// Diff Shiki 语法高亮调度器：按 Hunk 隔离防串色（P1-13）、摘要逆序展开级联重算与主题重绘
import type { DiffLine, DiffResponse } from '$lib/ipc';
import {
  PLAIN_TEXT_LANGUAGE,
  createShikiHighlightClient,
  resolveLanguageFromPath,
} from './shiki.worker';
import type {
  HighlightedToken,
  ShikiHighlightClient,
  ShikiThemeMode,
} from './shiki.worker';
import { makeChunkKey } from './unifiedDiffFormat';
import {
  buildHighlightInputsForLines,
  groupLinesByHunk,
  makeHighlightContextKey,
} from './diffViewerModel';

/** 高亮调度器只读状态快照 */
export interface DiffHighlightSnapshot {
  highlightedLines: Map<string, readonly HighlightedToken[]>;
  highlightLanguage: string;
  highlightPending: boolean;
}

/** 创建 Diff 高亮调度器的最小依赖注入 */
export interface DiffHighlightSchedulerDeps {
  externalShikiClient: ShikiHighlightClient | null;
  isDisposed: () => boolean;
  getSelectionGeneration: () => number;
  getActiveDiff: () => DiffResponse | null;
  getTheme: () => ShikiThemeMode;
  getExpandedChunks: () => ReadonlyMap<string, readonly DiffLine[]>;
  onStateChange: () => void;
}

/** Diff 语法高亮调度器接口 */
export interface DiffHighlightScheduler {
  /** 读取当前高亮状态副本 */
  getSnapshot(): DiffHighlightSnapshot;
  /** 重置文件级高亮缓存与检查点，并通知 Worker 开启新文件会话 */
  resetSession(nextContextKey: string | null, fallbackPath: string | null): void;
  /** 普通非摘要 Diff 按 Hunk 隔离语法状态执行全量高亮（P1-13） */
  scheduleFullDiffHighlight(
    diff: DiffResponse,
    capturedGeneration: number,
  ): Promise<void>;
  /** 摘要分片按 Hunk 串行高亮并自动级联重算受影响后片（P1-13） */
  scheduleHunkChunkHighlightCascade(
    diff: DiffResponse,
    hunkIndex: number,
    loadedChunkIndex: number,
    capturedGeneration: number,
  ): Promise<void>;
  /** 切换明暗主题时清空检查点并按全量或已展开分片顺序重算高亮 */
  rehighlightForTheme(
    diff: DiffResponse | null,
    nextTheme: ShikiThemeMode,
    capturedGeneration: number,
  ): Promise<void>;
  /** 等待当前所有在途高亮任务落定 */
  waitForHighlight(): Promise<void>;
  /** 作废所有在途高亮并释放自建 Shiki Worker 客户端 */
  dispose(): void;
}

/**
 * 创建 Diff 语法高亮调度器：
 * - 切文件/切基准/切主题时递增会话纪元并取消旧会话，阻断一切迟到高亮回写；
 * - 按 Hunk 彻底隔离语法状态，并在摘要分片逆序展开后自动级联重算后续分片。
 */
export function createDiffHighlightScheduler(
  deps: DiffHighlightSchedulerDeps,
): DiffHighlightScheduler {
  const { externalShikiClient } = deps;
  let ownedShikiClient: ShikiHighlightClient | null = null;

  let highlightedLines = new Map<string, readonly HighlightedToken[]>();
  let highlightLanguage: string = PLAIN_TEXT_LANGUAGE;
  let highlightPending = false;
  let activeHighlightTasks = 0;
  let highlightSessionEpoch = 0;
  let readyHighlightCheckpoints = new Set<string>();
  let hunkHighlightSeqs = new Map<number, number>();
  let hunkHighlightChains = new Map<number, Promise<void>>();
  const pendingHighlightPromises = new Set<Promise<void>>();

  function getShikiClient(): ShikiHighlightClient {
    if (externalShikiClient !== null) {
      return externalShikiClient;
    }
    if (ownedShikiClient === null) {
      ownedShikiClient = createShikiHighlightClient();
    }
    return ownedShikiClient;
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

  function clearHighlightBuffers(): void {
    highlightedLines = new Map();
    activeHighlightTasks = 0;
    highlightPending = false;
    highlightSessionEpoch += 1;
    readyHighlightCheckpoints = new Set();
    hunkHighlightSeqs = new Map();
    hunkHighlightChains = new Map();
  }

  function resetSession(nextContextKey: string | null, fallbackPath: string | null): void {
    clearHighlightBuffers();
    highlightLanguage =
      fallbackPath !== null ? resolveLanguageFromPath(fallbackPath) : PLAIN_TEXT_LANGUAGE;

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
    if (deps.isDisposed() || params.diff.kind !== 'Text' || params.lines.length === 0) {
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
    deps.onStateChange();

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

      const activeDiff = deps.getActiveDiff();
      // 切文件、切基准、切主题、源指纹变更或同 Hunk 已有更新重算批次时，严禁将旧高亮结果写回视图
      if (
        deps.isDisposed() ||
        params.capturedGeneration !== deps.getSelectionGeneration() ||
        params.capturedHighlightEpoch !== highlightSessionEpoch ||
        params.capturedTheme !== deps.getTheme() ||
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
        !deps.isDisposed() &&
        params.capturedGeneration === deps.getSelectionGeneration() &&
        params.capturedHighlightEpoch === highlightSessionEpoch
      ) {
        activeHighlightTasks = Math.max(0, activeHighlightTasks - 1);
        highlightPending = activeHighlightTasks > 0;
        deps.onStateChange();
      }
    }
  }

  async function runFullDiffHighlight(
    diff: DiffResponse,
    capturedGeneration: number,
  ): Promise<void> {
    const capturedHighlightEpoch = highlightSessionEpoch;
    const capturedTheme = deps.getTheme();
    const groups = groupLinesByHunk(diff);

    for (const group of groups) {
      if (
        deps.isDisposed() ||
        capturedGeneration !== deps.getSelectionGeneration() ||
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

  function scheduleFullDiffHighlight(
    diff: DiffResponse,
    capturedGeneration: number,
  ): Promise<void> {
    return trackHighlightPromise(runFullDiffHighlight(diff, capturedGeneration));
  }

  function scheduleHunkChunkHighlightCascade(
    diff: DiffResponse,
    hunkIndex: number,
    loadedChunkIndex: number,
    capturedGeneration: number,
  ): Promise<void> {
    const capturedHighlightEpoch = highlightSessionEpoch;
    const capturedTheme = deps.getTheme();
    const expandedChunks = deps.getExpandedChunks();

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
            deps.isDisposed() ||
            capturedGeneration !== deps.getSelectionGeneration() ||
            capturedHighlightEpoch !== highlightSessionEpoch ||
            hunkHighlightSeqs.get(hunkIndex) !== nextSeq
          ) {
            return;
          }
          const currentChunkKey = makeChunkKey(hunkIndex, idx);
          const lines = deps.getExpandedChunks().get(currentChunkKey);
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

  async function rehighlightForTheme(
    diff: DiffResponse | null,
    nextTheme: ShikiThemeMode,
    capturedGeneration: number,
  ): Promise<void> {
    clearHighlightBuffers();
    const capturedHighlightEpoch = highlightSessionEpoch;

    if (diff === null || diff.kind !== 'Text') {
      deps.onStateChange();
      return;
    }

    const client = externalShikiClient ?? ownedShikiClient;
    if (client !== null) {
      client.beginFileSession(makeHighlightContextKey(diff, nextTheme));
    }
    deps.onStateChange();

    if (!diff.summaryOnly && diff.lines.length > 0) {
      await scheduleFullDiffHighlight(diff, capturedGeneration);
      return;
    }

    // 摘要模式下按 Hunk 与分片升序重算已展开分片的高亮并隔离跨 Hunk 语法状态
    const orderedSlices = [...diff.chunks].sort((a, b) =>
      a.hunkIndex !== b.hunkIndex ? a.hunkIndex - b.hunkIndex : a.chunkIndex - b.chunkIndex,
    );
    for (const slice of orderedSlices) {
      if (
        deps.isDisposed() ||
        capturedGeneration !== deps.getSelectionGeneration() ||
        capturedHighlightEpoch !== highlightSessionEpoch
      ) {
        return;
      }
      const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
      const lines = deps.getExpandedChunks().get(chunkKey);
      if (!lines || lines.length === 0) {
        continue;
      }
      const nextSeq = (hunkHighlightSeqs.get(slice.hunkIndex) ?? 0) + 1;
      hunkHighlightSeqs.set(slice.hunkIndex, nextSeq);
      const prevCheckpoint =
        slice.chunkIndex > 0 ? makeChunkKey(slice.hunkIndex, slice.chunkIndex - 1) : null;
      await scheduleHighlightBatch({
        diff,
        lines,
        chunkIndex: slice.chunkIndex,
        capturedGeneration,
        capturedHighlightEpoch,
        capturedTheme: nextTheme,
        hunkIndex: slice.hunkIndex,
        capturedHunkSeq: nextSeq,
        resumeFromCheckpoint: prevCheckpoint,
        saveCheckpoint: chunkKey,
        resetGrammarState: false,
      });
    }
  }

  function getSnapshot(): DiffHighlightSnapshot {
    return {
      highlightedLines: new Map(highlightedLines),
      highlightLanguage,
      highlightPending,
    };
  }

  function dispose(): void {
    highlightSessionEpoch += 1;
    if (ownedShikiClient !== null) {
      ownedShikiClient.dispose();
      ownedShikiClient = null;
    }
  }

  return {
    getSnapshot,
    resetSession,
    scheduleFullDiffHighlight,
    scheduleHunkChunkHighlightCascade,
    rehighlightForTheme,
    waitForHighlight,
    dispose,
  };
}
