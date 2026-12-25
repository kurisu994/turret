// 提交文件 Diff 会话控制器：管理 basis:'Commit' 请求调度、文件切换、忽略空白、图片句柄回收与分片展开
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import type {
  DiffChunkSlice,
  DiffLine,
  DiffRequest,
  DiffResponse,
} from '$lib/ipc';
import {
  defaultCommitDiffFetcher,
  defaultReleaseCommitPreview,
  extractDiffPreviewHandles,
} from './commit-details-diff';
import { validateCommitDiffResponse } from './commit-details-validation';
import { createCommitDetailsChunkExpander } from './commit-details-chunk-expander';
import type {
  CommitDiffFetcher,
  CommitDiffValidationFailureReason,
  ExpectedCommitDiffContext,
  ImagePreviewReleaser,
} from './commit-details-types';

/** 提交文件 Diff 会话只读状态快照 */
export interface CommitDetailsDiffSnapshot {
  selectedFilePath: string | null;
  ignoreWhitespace: boolean;
  activeDiff: DiffResponse | null;
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>;
  expandingChunkKeys: ReadonlySet<string>;
  chunkErrors: ReadonlyMap<string, CommandError>;
  diffLoading: boolean;
  diffError: CommandError | null;
  diffSeq: number;
  activeDiffRequestId: string | null;
  droppedStaleDiffCount: number;
  lastDroppedDiffReason: CommitDiffValidationFailureReason | null;
  releasedPreviewHandles: string[];
}

/** 读取所属提交上下文的只读视图 */
export interface CommitDetailsSessionHostContext {
  repoId: string | null;
  commitOid: string | null;
  hasDetail: boolean;
  selectedParentOid: string | null;
  stateVersion: number;
  indexVersion: number;
  generation: number;
}

/** 创建提交文件 Diff 会话的最小依赖注入 */
export interface CommitDetailsDiffSessionDeps {
  diffFetcher?: CommitDiffFetcher;
  releasePreview?: ImagePreviewReleaser;
  initialIgnoreWhitespace?: boolean;
  isDisposed: () => boolean;
  getHostContext: () => CommitDetailsSessionHostContext;
  onStateChange: () => void;
}

/** 提交文件 Diff 会话接口 */
export interface CommitDetailsDiffSession {
  /** 读取当前文件 Diff、分片、竞态计数与已释放句柄快照 */
  getSnapshot(): CommitDetailsDiffSnapshot;
  /** 判定当前 Diff 区是否处于无内容且非加载、无错误的空闲态 */
  isEmptyIdle(): boolean;
  /** 读取当前选中变更文件路径 */
  getSelectedFilePath(): string | null;
  /** 更新当前选中变更文件路径（仅更新选择，不直接触发广播或拉取） */
  setSelectedFilePath(repoPath: string | null): void;
  /** 仅作废并清空文件 Diff 与分片状态，释放当前图片预览句柄 */
  clearDiffStateOnly(): void;
  /** 切换提交或清空时同步清除选中路径与全部 Diff 状态 */
  resetForNewCommit(): void;
  /** 拉取指定变更文件的 basis:'Commit' Diff（含全维度竞态守卫与句柄清理） */
  fetchFileDiff(params: { repoPath: string }): Promise<DiffResponse | null>;
  /** 选中提交内变更文件并拉取对应 Diff */
  selectFile(repoPath: string | null): Promise<DiffResponse | null>;
  /** 切换 Ignore Whitespace 并在存在选中文件时重拉 Diff */
  setIgnoreWhitespace(nextValue: boolean): Promise<DiffResponse | null>;
  /** 展开提交大 Diff 的指定分片切片 */
  expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null>;
  /** 重试拉取当前选中文件的 Diff */
  reloadDiff(): Promise<DiffResponse | null>;
  /** 经去重集合保护后单次释放指定图片预览句柄 */
  releasePreviewHandle(handle: string, ctx?: { repoId?: string }): Promise<void>;
  /** 销毁时作废在途请求、清空分片并回收活跃图片预览句柄 */
  dispose(): void;
}

/**
 * 创建提交文件 Diff 会话：
 * - 维护 diffSeq 与图片预览句柄去重释放集合；
 * - 任何迟到的跨仓、旧提交、旧 Parent、旧文件响应一律丢弃并及时回收其图片预览句柄。
 */
export function createCommitDetailsDiffSession(
  deps: CommitDetailsDiffSessionDeps,
): CommitDetailsDiffSession {
  const diffFetcher: CommitDiffFetcher =
    deps.diffFetcher ?? defaultCommitDiffFetcher;
  const releasePreviewFn: ImagePreviewReleaser =
    deps.releasePreview ?? defaultReleaseCommitPreview;

  let selectedFilePath: string | null = null;
  let ignoreWhitespace = deps.initialIgnoreWhitespace ?? false;
  let baseDiff: DiffResponse | null = null;
  let activeDiff: DiffResponse | null = null;
  let diffLoading = false;
  let diffError: CommandError | null = null;

  let diffSeq = 0;
  let activeDiffPending: ExpectedCommitDiffContext | null = null;
  let droppedStaleDiffCount = 0;
  let lastDroppedDiffReason: CommitDiffValidationFailureReason | null = null;

  const releasedPreviewHandleSet = new Set<string>();
  const releasedPreviewHandles: string[] = [];

  async function releaseHandleOnce(
    handle: string,
    ctx?: { repoId?: string },
  ): Promise<void> {
    const normalized = handle.trim();
    if (normalized.length === 0 || releasedPreviewHandleSet.has(normalized)) {
      return;
    }
    releasedPreviewHandleSet.add(normalized);
    releasedPreviewHandles.push(normalized);
    try {
      await releasePreviewFn(normalized, ctx);
    } catch {
      // 忽略释放回调异常
    }
  }

  function releaseDiffHandles(
    targetDiff: DiffResponse | null,
    keepDiff: DiffResponse | null,
  ): void {
    if (targetDiff === null) {
      return;
    }
    const keepSet = new Set<string>(extractDiffPreviewHandles(keepDiff));
    for (const handle of extractDiffPreviewHandles(targetDiff)) {
      if (!keepSet.has(handle)) {
        void releaseHandleOnce(handle, { repoId: targetDiff.repoId });
      }
    }
  }

  const chunkExpander = createCommitDetailsChunkExpander({
    diffFetcher,
    isDisposed: deps.isDisposed,
    getContext: () => {
      const host = deps.getHostContext();
      return {
        repoId: host.repoId,
        commitOid: host.commitOid,
        selectedFilePath,
        baseDiff,
        activeDiff,
        generation: host.generation,
        diffSeq,
      };
    },
    onMergedDiff: (mergedDiff) => {
      activeDiff = mergedDiff;
    },
    releaseRejectedHandles: (response) => {
      releaseDiffHandles(response, activeDiff);
    },
    onDroppedStaleDiff: (reason, shouldEmit) => {
      droppedStaleDiffCount += 1;
      lastDroppedDiffReason = reason;
      if (shouldEmit) {
        deps.onStateChange();
      }
    },
    onStateChange: deps.onStateChange,
  });

  function clearDiffStateOnly(): void {
    diffSeq += 1;
    activeDiffPending = null;
    releaseDiffHandles(activeDiff, null);
    baseDiff = null;
    activeDiff = null;
    chunkExpander.reset();
    diffLoading = false;
    diffError = null;
  }

  function resetForNewCommit(): void {
    selectedFilePath = null;
    clearDiffStateOnly();
  }

  async function fetchFileDiff(params: {
    repoPath: string;
  }): Promise<DiffResponse | null> {
    const host = deps.getHostContext();
    if (
      deps.isDisposed() ||
      host.repoId === null ||
      host.commitOid === null ||
      params.repoPath.length === 0
    ) {
      return null;
    }

    const capturedGeneration = host.generation;
    diffSeq += 1;
    const capturedDiffSeq = diffSeq;
    const capturedRepoId = host.repoId;
    const capturedCommitOid = host.commitOid;
    const capturedParentOid = host.selectedParentOid;
    const capturedIgnoreWhitespace = ignoreWhitespace;
    const capturedStateVersion = host.stateVersion;
    const capturedIndexVersion = host.indexVersion;
    const requestId = `commit-diff-${capturedGeneration}-${capturedDiffSeq}`;

    const expected: ExpectedCommitDiffContext = {
      repoId: capturedRepoId,
      commitOid: capturedCommitOid,
      parentOid: capturedParentOid,
      repoPath: params.repoPath,
      ignoreWhitespace: capturedIgnoreWhitespace,
      stateVersion: capturedStateVersion,
      indexVersion: capturedIndexVersion,
      requestId,
      diffSeq: capturedDiffSeq,
      generation: capturedGeneration,
      hunkIndex: null,
      chunkIndex: 0,
    };

    activeDiffPending = expected;
    releaseDiffHandles(activeDiff, null);
    baseDiff = null;
    activeDiff = null;
    chunkExpander.reset();
    diffLoading = true;
    diffError = null;
    deps.onStateChange();

    const requestPayload: DiffRequest = {
      repoId: capturedRepoId,
      repoPath: params.repoPath,
      basis: 'Commit',
      ignoreWhitespace: capturedIgnoreWhitespace,
      stateVersion: capturedStateVersion,
      indexVersion: capturedIndexVersion,
      requestId,
      commitOid: capturedCommitOid,
      parentOid: capturedParentOid,
    };

    try {
      const response = await diffFetcher(requestPayload);

      // 竞态检查 1：组件销毁、上下文切走、或已有更新的 Diff 请求覆盖
      if (deps.isDisposed()) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'disposed';
        return null;
      }
      if (capturedGeneration !== deps.getHostContext().generation) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'generation_mismatch';
        deps.onStateChange();
        return null;
      }
      if (
        capturedDiffSeq !== diffSeq ||
        activeDiffPending === null ||
        activeDiffPending.requestId !== requestId
      ) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'superseded_request';
        deps.onStateChange();
        return null;
      }

      // 竞态检查 2：严格校验响应体 (repoId, basis:'Commit', commitOid, parentOid, repoPath, requestId)
      const validation = validateCommitDiffResponse(response, expected);
      if (!validation.valid) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = validation.reason;
        diffLoading = false;
        activeDiffPending = null;
        deps.onStateChange();
        return null;
      }

      releaseDiffHandles(activeDiff, response);
      baseDiff = response;
      activeDiff = response;
      chunkExpander.reset();
      diffLoading = false;
      diffError = null;
      activeDiffPending = null;
      deps.onStateChange();
      return response;
    } catch (err) {
      if (deps.isDisposed()) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'disposed';
        return null;
      }
      if (capturedGeneration !== deps.getHostContext().generation) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'generation_mismatch';
        deps.onStateChange();
        return null;
      }
      if (
        capturedDiffSeq !== diffSeq ||
        activeDiffPending === null ||
        activeDiffPending.requestId !== requestId
      ) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'superseded_request';
        deps.onStateChange();
        return null;
      }

      diffLoading = false;
      activeDiffPending = null;
      diffError = normalizeCommandError(err);
      deps.onStateChange();
      return null;
    }
  }

  async function selectFile(repoPath: string | null): Promise<DiffResponse | null> {
    const host = deps.getHostContext();
    if (
      deps.isDisposed() ||
      host.repoId === null ||
      host.commitOid === null ||
      !host.hasDetail
    ) {
      return null;
    }
    const nextPath =
      typeof repoPath === 'string' && repoPath.length > 0 ? repoPath : null;
    if (nextPath === null) {
      selectedFilePath = null;
      clearDiffStateOnly();
      deps.onStateChange();
      return null;
    }
    if (
      selectedFilePath === nextPath &&
      (diffLoading || (activeDiff !== null && activeDiff.repoPath === nextPath))
    ) {
      return activeDiff;
    }
    selectedFilePath = nextPath;
    clearDiffStateOnly();
    deps.onStateChange();
    return await fetchFileDiff({ repoPath: nextPath });
  }

  async function setIgnoreWhitespace(nextValue: boolean): Promise<DiffResponse | null> {
    if (ignoreWhitespace === nextValue) {
      return activeDiff;
    }
    ignoreWhitespace = nextValue;
    const host = deps.getHostContext();
    if (
      selectedFilePath === null ||
      host.repoId === null ||
      host.commitOid === null ||
      !host.hasDetail
    ) {
      deps.onStateChange();
      return null;
    }
    clearDiffStateOnly();
    deps.onStateChange();
    return await fetchFileDiff({ repoPath: selectedFilePath });
  }

  async function reloadDiff(): Promise<DiffResponse | null> {
    const host = deps.getHostContext();
    if (
      deps.isDisposed() ||
      host.repoId === null ||
      host.commitOid === null ||
      !host.hasDetail ||
      selectedFilePath === null
    ) {
      return null;
    }
    return await fetchFileDiff({ repoPath: selectedFilePath });
  }

  function getSnapshot(): CommitDetailsDiffSnapshot {
    const chunkSnapshot = chunkExpander.getSnapshot();
    return {
      selectedFilePath,
      ignoreWhitespace,
      activeDiff,
      expandedChunks: chunkSnapshot.expandedChunks,
      expandingChunkKeys: chunkSnapshot.expandingChunkKeys,
      chunkErrors: chunkSnapshot.chunkErrors,
      diffLoading,
      diffError,
      diffSeq,
      activeDiffRequestId: activeDiffPending?.requestId ?? null,
      droppedStaleDiffCount,
      lastDroppedDiffReason,
      releasedPreviewHandles: [...releasedPreviewHandles],
    };
  }

  function isEmptyIdle(): boolean {
    return activeDiff === null && !diffLoading && diffError === null;
  }

  function dispose(): void {
    diffSeq += 1;
    activeDiffPending = null;
    releaseDiffHandles(activeDiff, null);
    baseDiff = null;
    activeDiff = null;
    chunkExpander.reset();
  }

  return {
    getSnapshot,
    isEmptyIdle,
    getSelectedFilePath: () => selectedFilePath,
    setSelectedFilePath: (repoPath) => {
      selectedFilePath = repoPath;
    },
    clearDiffStateOnly,
    resetForNewCommit,
    fetchFileDiff,
    selectFile,
    setIgnoreWhitespace,
    expandChunk: chunkExpander.expandChunk,
    reloadDiff,
    releasePreviewHandle: releaseHandleOnce,
    dispose,
  };
}
