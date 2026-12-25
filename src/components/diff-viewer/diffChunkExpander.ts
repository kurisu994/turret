// 大 Diff 按分片按需展开控制器：去重、源指纹竞态保护、错误隔离与展开后高亮触发
import { normalizeCommandError } from '$lib/ipc';
import type {
  CommandError,
  DiffChunkSlice,
  DiffLine,
  DiffRequest,
  DiffResponse,
} from '$lib/ipc';
import { makeChunkKey } from './unifiedDiffFormat';
import { validateDiffResponse } from './diffViewerModel';
import type {
  DiffFetcher,
  DiffResponseValidationFailureReason,
  DiffSelectionTarget,
  ExpectedDiffResponseContext,
} from './diffViewerModel';

/** 分片展开器只读状态快照 */
export interface DiffChunkExpanderSnapshot {
  expandedChunks: Map<string, readonly DiffLine[]>;
  expandingChunkKeys: Set<string>;
  chunkErrors: Map<string, CommandError>;
}

/** 创建分片展开器的最小依赖注入 */
export interface DiffChunkExpanderDeps {
  fetcher: DiffFetcher;
  isDisposed: () => boolean;
  getTarget: () => DiffSelectionTarget | null;
  getActiveDiff: () => DiffResponse | null;
  getSelectionGeneration: () => number;
  nextRequestCounter: () => number;
  releaseRejectedDiffHandles: (rejectedDiff: DiffResponse) => void;
  onDroppedStale: (reason: DiffResponseValidationFailureReason) => void;
  onChunkExpanded: (
    baseDiff: DiffResponse,
    hunkIndex: number,
    chunkIndex: number,
    capturedGeneration: number,
  ) => void;
  onStateChange: () => void;
}

/** 大 Diff 分片按需展开器接口 */
export interface DiffChunkExpander {
  /** 读取当前已展开分片的只读引用（供高亮调度器级联扫描） */
  getExpandedChunks(): ReadonlyMap<string, readonly DiffLine[]>;
  /** 读取分片状态快照副本 */
  getSnapshot(): DiffChunkExpanderSnapshot;
  /** 重置全部分片缓存、加载态与单分片错误 */
  reset(): void;
  /** 按指定 Hunk/Chunk 切片拉取并验证单分片 Diff 响应 */
  expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null>;
}

/**
 * 创建大 Diff 分片按需展开器：
 * - 单分片加载与错误彼此隔离，不覆盖已展开的其余 Hunk；
 * - 严格核对代际与源指纹，迟到或失配响应立即丢弃并释放其图片预览句柄。
 */
export function createDiffChunkExpander(deps: DiffChunkExpanderDeps): DiffChunkExpander {
  let expandedChunks = new Map<string, readonly DiffLine[]>();
  let expandingChunkKeys = new Set<string>();
  let chunkErrors = new Map<string, CommandError>();

  function reset(): void {
    expandedChunks = new Map();
    expandingChunkKeys = new Set();
    chunkErrors = new Map();
  }

  function getExpandedChunks(): ReadonlyMap<string, readonly DiffLine[]> {
    return expandedChunks;
  }

  function getSnapshot(): DiffChunkExpanderSnapshot {
    return {
      expandedChunks: new Map(expandedChunks),
      expandingChunkKeys: new Set(expandingChunkKeys),
      chunkErrors: new Map(chunkErrors),
    };
  }

  async function expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null> {
    const activeDiff = deps.getActiveDiff();
    if (deps.isDisposed() || deps.getTarget() === null || activeDiff === null) {
      return null;
    }

    const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
    if (expandedChunks.has(chunkKey) || expandingChunkKeys.has(chunkKey)) {
      return null;
    }

    const capturedGeneration = deps.getSelectionGeneration();
    const capturedBaseDiff = activeDiff;
    const requestId = `diff-chunk-${capturedGeneration}-${deps.nextRequestCounter()}`;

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
    deps.onStateChange();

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
      const response = await deps.fetcher(requestPayload);
      const currentActiveDiff = deps.getActiveDiff();

      if (
        deps.isDisposed() ||
        capturedGeneration !== deps.getSelectionGeneration() ||
        currentActiveDiff === null ||
        currentActiveDiff.sourceFingerprint !== capturedBaseDiff.sourceFingerprint
      ) {
        deps.releaseRejectedDiffHandles(response);
        deps.onDroppedStale('source_fingerprint_mismatch');
        deps.onStateChange();
        return null;
      }

      const validation = validateDiffResponse(response, expected);
      if (!validation.valid) {
        deps.releaseRejectedDiffHandles(response);
        deps.onDroppedStale(validation.reason);
        const cleanedExpanding = new Set(expandingChunkKeys);
        cleanedExpanding.delete(chunkKey);
        expandingChunkKeys = cleanedExpanding;
        deps.onStateChange();
        return null;
      }

      const nextExpanded = new Map(expandedChunks);
      nextExpanded.set(chunkKey, response.lines);
      expandedChunks = nextExpanded;

      const cleanedExpanding = new Set(expandingChunkKeys);
      cleanedExpanding.delete(chunkKey);
      expandingChunkKeys = cleanedExpanding;
      deps.onStateChange();

      if (response.kind === 'Text' && response.lines.length > 0) {
        deps.onChunkExpanded(
          capturedBaseDiff,
          slice.hunkIndex,
          slice.chunkIndex,
          capturedGeneration,
        );
      }

      return response;
    } catch (err) {
      if (deps.isDisposed() || capturedGeneration !== deps.getSelectionGeneration()) {
        deps.onDroppedStale('request_id_mismatch');
        deps.onStateChange();
        return null;
      }

      const cleanedExpanding = new Set(expandingChunkKeys);
      cleanedExpanding.delete(chunkKey);
      expandingChunkKeys = cleanedExpanding;

      const updatedErrors = new Map(chunkErrors);
      updatedErrors.set(chunkKey, normalizeCommandError(err));
      chunkErrors = updatedErrors;
      deps.onStateChange();
      return null;
    }
  }

  return {
    getExpandedChunks,
    getSnapshot,
    reset,
    expandChunk,
  };
}
