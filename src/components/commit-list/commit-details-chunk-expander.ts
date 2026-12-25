// 提交大 Diff 单分片按需展开控制器：五重竞态守卫、增量合并（R1-P1-14）与分片错误隔离
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import type {
  DiffChunkSlice,
  DiffLine,
  DiffRequest,
  DiffResponse,
} from '$lib/ipc';
import {
  makeChunkKey,
  mergeCommitDiffChunkResponse,
} from './commit-details-diff';
import {
  normalizeOptionalOid,
  validateCommitDiffResponse,
} from './commit-details-validation';
import type {
  CommitDiffFetcher,
  CommitDiffValidationFailureReason,
  ExpectedCommitDiffContext,
} from './commit-details-types';

/** 提交分片展开器只读状态快照 */
export interface CommitDetailsChunkSnapshot {
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>;
  expandingChunkKeys: ReadonlySet<string>;
  chunkErrors: ReadonlyMap<string, CommandError>;
}

/** 分片展开器读取所属提交与基准 Diff 状态的上下文视图 */
export interface CommitDetailsChunkRuntimeContext {
  repoId: string | null;
  commitOid: string | null;
  selectedFilePath: string | null;
  baseDiff: DiffResponse | null;
  activeDiff: DiffResponse | null;
  generation: number;
  diffSeq: number;
}

/** 创建提交分片展开器的最小依赖注入 */
export interface CommitDetailsChunkExpanderDeps {
  diffFetcher: CommitDiffFetcher;
  isDisposed: () => boolean;
  getContext: () => CommitDetailsChunkRuntimeContext;
  onMergedDiff: (mergedDiff: DiffResponse) => void;
  releaseRejectedHandles: (response: DiffResponse) => void;
  onDroppedStaleDiff: (
    reason: CommitDiffValidationFailureReason,
    shouldEmit: boolean,
  ) => void;
  onStateChange: () => void;
}

/** 提交大 Diff 单分片展开器接口 */
export interface CommitDetailsChunkExpander {
  /** 读取当前分片展开态与单分片错误 */
  getSnapshot(): CommitDetailsChunkSnapshot;
  /** 重置全部分片缓存、加载态与错误 */
  reset(): void;
  /** 按指定切片拉取单分片 Diff 并增量合并回基准目录（不覆盖其余 Hunk） */
  expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null>;
}

/**
 * 创建提交大 Diff 单分片展开器：
 * - 严格绑定 (generation, diffSeq, sourceFingerprint, repoPath, parentOid) 五重守卫；
 * - 任何迟到、切父、换提交或指纹漂移的响应立即释放其图片预览句柄并丢弃。
 */
export function createCommitDetailsChunkExpander(
  deps: CommitDetailsChunkExpanderDeps,
): CommitDetailsChunkExpander {
  let expandedChunks: ReadonlyMap<string, readonly DiffLine[]> = new Map();
  let expandingChunkKeys: ReadonlySet<string> = new Set();
  let chunkErrors: ReadonlyMap<string, CommandError> = new Map();
  let chunkRequestSeq = 0;

  function reset(): void {
    expandedChunks = new Map();
    expandingChunkKeys = new Set();
    chunkErrors = new Map();
  }

  function getSnapshot(): CommitDetailsChunkSnapshot {
    return {
      expandedChunks,
      expandingChunkKeys,
      chunkErrors,
    };
  }

  function clearExpandingKey(chunkKey: string): void {
    const cleaned = new Set(expandingChunkKeys);
    cleaned.delete(chunkKey);
    expandingChunkKeys = cleaned;
  }

  async function expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null> {
    const ctx = deps.getContext();
    if (
      deps.isDisposed() ||
      ctx.repoId === null ||
      ctx.commitOid === null ||
      ctx.selectedFilePath === null ||
      ctx.baseDiff === null
    ) {
      return null;
    }

    const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
    if (expandedChunks.has(chunkKey) || expandingChunkKeys.has(chunkKey)) {
      return ctx.activeDiff;
    }

    const capturedGeneration = ctx.generation;
    const capturedDiffSeq = ctx.diffSeq;
    const capturedBaseDiff = ctx.baseDiff;
    const capturedRepoId = capturedBaseDiff.repoId;
    const capturedCommitOid =
      normalizeOptionalOid(capturedBaseDiff.commitOid) ?? ctx.commitOid;
    const capturedParentOid = normalizeOptionalOid(capturedBaseDiff.parentOid);
    const capturedRepoPath = capturedBaseDiff.repoPath;
    const capturedIgnoreWhitespace = capturedBaseDiff.ignoreWhitespace;
    const capturedStateVersion = capturedBaseDiff.stateVersion;
    const capturedIndexVersion = capturedBaseDiff.indexVersion;

    chunkRequestSeq += 1;
    const requestId = `commit-diff-chunk-${capturedGeneration}-${capturedDiffSeq}-${chunkRequestSeq}`;

    const expected: ExpectedCommitDiffContext = {
      repoId: capturedRepoId,
      commitOid: capturedCommitOid,
      parentOid: capturedParentOid,
      repoPath: capturedRepoPath,
      ignoreWhitespace: capturedIgnoreWhitespace,
      stateVersion: capturedStateVersion,
      indexVersion: capturedIndexVersion,
      requestId,
      diffSeq: capturedDiffSeq,
      generation: capturedGeneration,
      hunkIndex: slice.hunkIndex,
      chunkIndex: slice.chunkIndex,
      expectedSourceFingerprint: capturedBaseDiff.sourceFingerprint,
    };

    const nextExpanding = new Set(expandingChunkKeys);
    nextExpanding.add(chunkKey);
    expandingChunkKeys = nextExpanding;

    if (chunkErrors.has(chunkKey)) {
      const nextErrors = new Map(chunkErrors);
      nextErrors.delete(chunkKey);
      chunkErrors = nextErrors;
    }
    deps.onStateChange();

    const requestPayload: DiffRequest = {
      repoId: capturedRepoId,
      repoPath: capturedRepoPath,
      basis: 'Commit',
      ignoreWhitespace: capturedIgnoreWhitespace,
      stateVersion: capturedStateVersion,
      indexVersion: capturedIndexVersion,
      requestId,
      commitOid: capturedCommitOid,
      parentOid: capturedParentOid,
      hunkIndex: slice.hunkIndex,
      chunkIndex: slice.chunkIndex,
    };

    try {
      const response = await deps.diffFetcher(requestPayload);

      if (deps.isDisposed()) {
        deps.releaseRejectedHandles(response);
        deps.onDroppedStaleDiff('disposed', false);
        return null;
      }

      const latest = deps.getContext();
      if (capturedGeneration !== latest.generation) {
        deps.releaseRejectedHandles(response);
        deps.onDroppedStaleDiff('generation_mismatch', true);
        return null;
      }
      if (capturedDiffSeq !== latest.diffSeq) {
        deps.releaseRejectedHandles(response);
        deps.onDroppedStaleDiff('superseded_request', true);
        return null;
      }
      if (
        latest.baseDiff === null ||
        latest.baseDiff.sourceFingerprint !== capturedBaseDiff.sourceFingerprint ||
        latest.baseDiff.repoPath !== capturedRepoPath ||
        normalizeOptionalOid(latest.baseDiff.parentOid) !== capturedParentOid
      ) {
        deps.releaseRejectedHandles(response);
        clearExpandingKey(chunkKey);
        deps.onDroppedStaleDiff('source_fingerprint_mismatch', true);
        return null;
      }

      const validation = validateCommitDiffResponse(response, expected);
      if (!validation.valid) {
        deps.releaseRejectedHandles(response);
        clearExpandingKey(chunkKey);
        deps.onDroppedStaleDiff(validation.reason, true);
        return null;
      }

      // 增量合并单分片响应到初始大 Diff 基准目录，绝不覆盖其余 Hunk（R1-P1-14）
      const nextExpanded = new Map(expandedChunks);
      nextExpanded.set(chunkKey, response.lines);
      expandedChunks = nextExpanded;
      clearExpandingKey(chunkKey);

      const merged = mergeCommitDiffChunkResponse(
        latest.baseDiff,
        response,
        expandedChunks,
      );
      deps.onMergedDiff(merged);
      deps.onStateChange();
      return merged;
    } catch (err) {
      if (deps.isDisposed()) {
        deps.onDroppedStaleDiff('disposed', false);
        return null;
      }
      const latest = deps.getContext();
      if (capturedGeneration !== latest.generation) {
        deps.onDroppedStaleDiff('generation_mismatch', true);
        return null;
      }
      if (capturedDiffSeq !== latest.diffSeq) {
        deps.onDroppedStaleDiff('superseded_request', true);
        return null;
      }
      if (
        latest.baseDiff === null ||
        latest.baseDiff.sourceFingerprint !== capturedBaseDiff.sourceFingerprint ||
        latest.baseDiff.repoPath !== capturedRepoPath ||
        normalizeOptionalOid(latest.baseDiff.parentOid) !== capturedParentOid
      ) {
        clearExpandingKey(chunkKey);
        deps.onDroppedStaleDiff('source_fingerprint_mismatch', true);
        return null;
      }

      clearExpandingKey(chunkKey);
      const nextErrors = new Map(chunkErrors);
      nextErrors.set(chunkKey, normalizeCommandError(err));
      chunkErrors = nextErrors;
      deps.onStateChange();
      return null;
    }
  }

  return {
    getSnapshot,
    reset,
    expandChunk,
  };
}
